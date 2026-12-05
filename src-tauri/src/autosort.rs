//! Auto-sort: while StepMaster runs (window or tray), loose files in Downloads (and, if asked,
//! on the Desktop) are moved into folders by type: Documents, Pictures, Installers…
//! Only top-level files are moved (never folders), nothing is deleted, every batch goes to the
//! journal with the list of moves, so "Put back" returns each file to where it was.
use crate::downloads::{category_of, known_folder};
use crate::journal;
use crate::settings::write_json;
use crate::util::{self, tr, Res, FILE_ATTRIBUTE_REPARSE_POINT};
use crate::AppState;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::os::windows::fs::MetadataExt;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager};

const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
/// A file younger than this is never touched, even by "Sort now" (a download may be finishing).
const MIN_AGE: u64 = 120;
/// Delays the user can pick, in minutes.
const DELAYS: [u32; 4] = [0, 60, 1440, 10080];
/// One journal row collects the moves of this many seconds, so it isn't one row per file.
const MERGE_WINDOW: u64 = 6 * 3600;
const MAX_MOVES_PER_ENTRY: usize = 2000;

/// Serializes the background loop, "Sort now" and option changes.
static LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Options {
    pub enabled: bool,
    pub downloads: bool,
    pub desktop: bool,
    /// Minutes a file stays where it landed before it is moved (0 = right away).
    pub delay: u32,
    /// Give files named like "IMG_20241203_123456" or "1701234567890" a readable name.
    pub rename: bool,
    /// Types that stay where they are.
    pub off: Vec<String>,
    /// Type -> the user's own folder for it (anywhere, any drive). Missing = default folder.
    pub dirs: BTreeMap<String, String>,
}

impl Default for Options {
    fn default() -> Self {
        Self { enabled: false, downloads: true, desktop: false, delay: 60, rename: true, off: Vec::new(), dirs: BTreeMap::new() }
    }
}

/// Every type the sorter knows, in the order the UI shows them.
pub const CATS: [&str; 9] = ["pictures", "documents", "videos", "audio", "archives", "installers", "images", "torrents", "other"];

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Saved {
    options: Options,
    last_run: u64,
    last_moved: u32,
    total_moved: u64,
    /// Files the user put back from the journal: they stay where they are (lowercase paths).
    keep: Vec<String>,
}

fn key(p: &Path) -> String {
    p.to_string_lossy().to_lowercase()
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SortState {
    pub options: Options,
    /// Unix seconds of the last pass that moved something (0 = never).
    pub last_run: u64,
    pub last_moved: u32,
    pub total_moved: u64,
    pub downloads_path: String,
    pub desktop_path: String,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn file(data: &Path) -> PathBuf {
    data.join("autosort.json")
}

fn load(data: &Path) -> Saved {
    let mut s: Saved = std::fs::read_to_string(file(data)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    if !DELAYS.contains(&s.options.delay) {
        s.options.delay = 60;
    }
    s
}

fn roots() -> (Option<PathBuf>, Option<PathBuf>) {
    (known_folder("{374DE290-123F-4565-9164-39C4925E467B}", "Downloads"), known_folder("Desktop", "Desktop"))
}

/// Folder names: Russian/Ukrainian UI gets Russian names, every other language English ones.
/// A folder that already exists under either name is reused, so switching language doesn't
/// split one category into two folders.
fn names(cat: &str) -> (&'static str, &'static str) {
    match cat {
        "installers" => ("Установщики", "Installers"),
        "archives" => ("Архивы", "Archives"),
        "images" => ("Образы дисков", "Disk images"),
        "videos" => ("Видео", "Videos"),
        "pictures" => ("Картинки", "Pictures"),
        "audio" => ("Музыка", "Music"),
        "documents" => ("Документы", "Documents"),
        "torrents" => ("Торренты", "Torrents"),
        _ => ("Другое", "Other"),
    }
}

/// First word of a readable name for a file of this type.
fn word(cat: &str) -> &'static str {
    let ru = { let l = util::LANG.read(); l.as_str() == "ru" || l.as_str() == "uk" };
    let (r, e) = match cat {
        "pictures" => ("Картинка", "Image"),
        "videos" => ("Видео", "Video"),
        "audio" => ("Аудио", "Audio"),
        "documents" => ("Документ", "Document"),
        "archives" => ("Архив", "Archive"),
        "installers" => ("Установщик", "Installer"),
        "images" => ("Образ", "Disk image"),
        "torrents" => ("Торрент", "Torrent"),
        _ => ("Файл", "File"),
    };
    if ru { r } else { e }
}

/// Camera / messenger / download prefixes that say nothing about the file.
const NOISE_WORDS: &[&str] = &[
    "img", "image", "images", "photo", "photos", "pic", "pict", "picture", "vid", "video", "mov", "dsc", "dscn", "dcim",
    "pxl", "mvimg", "file", "files", "download", "doc", "document", "scan", "untitled", "telegram", "whatsapp", "wa",
    "signal", "snapchat", "fb", "received", "attachment", "audio", "voice", "rec", "record", "recording", "temp", "tmp",
    "copy", "x", "e", "n", "p", "s", "v",
];

/// True for names nobody can read: digits with camera prefixes, or long hex / GUID strings.
pub fn is_meaningless(stem: &str) -> bool {
    let s = stem.trim();
    if s.is_empty() {
        return false;
    }
    let hexish = s.chars().all(|c| c.is_ascii_hexdigit() || c == '-' || c == '_');
    let alnum = s.chars().filter(|c| c.is_ascii_alphanumeric()).count();
    if hexish && alnum >= 16 && s.chars().any(|c| c.is_ascii_digit()) {
        return true;
    }
    let digits = s.chars().filter(|c| c.is_ascii_digit()).count();
    if digits < 4 {
        return false;
    }
    // Letter runs ("IMG", "photo") that carry a meaning make the name readable.
    let mut word = String::new();
    let mut meaningful = false;
    for c in s.chars().chain(std::iter::once(' ')) {
        if c.is_alphabetic() {
            word.extend(c.to_lowercase());
        } else if !word.is_empty() {
            if !NOISE_WORDS.contains(&word.as_str()) {
                meaningful = true;
            }
            word.clear();
        }
    }
    !meaningful
}

/// Local "YYYY-MM-DD HH-MM" for a file time (Windows' own time zone rules).
fn local_stamp(t: SystemTime) -> String {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
    let secs = t.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let ticks = (secs + 11_644_473_600) * 10_000_000;
    let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let mut local = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let ok = unsafe { FileTimeToLocalFileTime(&ft, &mut local) } != 0;
    let lt = if ok { ((u64::from(local.dwHighDateTime) << 32) | u64::from(local.dwLowDateTime)) / 10_000_000 - 11_644_473_600 } else { secs };
    let day = crate::programs::civil_from_days((lt / 86_400) as i64);
    let rem = lt % 86_400;
    format!("{day} {:02}-{:02}", rem / 3600, rem % 3600 / 60)
}

/// The name a file gets in its new folder.
fn new_name(name: &str, cat: &str, rename: bool, when: SystemTime) -> String {
    if !rename {
        return name.to_string();
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (name, String::new()),
    };
    if !is_meaningless(stem) {
        return name.to_string();
    }
    format!("{} {}{}", word(cat), local_stamp(when), ext.to_lowercase())
}

fn pick_dir(base: &Path, (ru, en): (&str, &str)) -> PathBuf {
    for n in [ru, en] {
        if base.join(n).is_dir() {
            return base.join(n);
        }
    }
    let lang = util::LANG.read().clone();
    base.join(if lang == "ru" || lang == "uk" { ru } else { en })
}

/// Where a file from `root` goes: Downloads\<type>, Desktop\Sorted\<type>.
fn target_base(root: &Path, desktop: bool) -> PathBuf {
    if desktop {
        pick_dir(root, ("Разобрано", "Sorted"))
    } else {
        root.to_path_buf()
    }
}

/// What to do with one top-level entry: Some(category) = move it there, None = leave it.
fn decide(name: &str, attrs: u32, is_file: bool, age: u64, delay_secs: u64, desktop: bool) -> Option<&'static str> {
    if !is_file || attrs & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM | FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return None;
    }
    if age < MIN_AGE.max(delay_secs) {
        return None;
    }
    let lower = name.to_lowercase();
    if lower == "desktop.ini" || lower == "thumbs.db" || lower.starts_with("~$") || lower.starts_with('.') {
        return None;
    }
    let ext = lower.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    // Shortcuts are what a desktop is for; StepMaster's own exe stays where the user keeps it.
    if ["lnk", "url", "website", "appref-ms"].contains(&ext) || lower.starts_with("stepmaster") && ext == "exe" {
        return None;
    }
    let cat = category_of(ext);
    if cat == "partial" {
        return None;
    }
    let _ = desktop;
    Some(cat)
}

/// "name.ext" → "name (2).ext", "name (3).ext"… until the name is free.
fn free_name(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name.to_string(), String::new()),
    };
    (2..10_000).map(|i| dir.join(format!("{stem} ({i}){ext}"))).find(|p| !p.exists()).unwrap_or(first)
}

fn age_of(md: &std::fs::Metadata, now: SystemTime) -> u64 {
    // The newer of "created" and "changed": a download keeps the server's date as "changed"
    // sometimes, but "created" is always when it landed here.
    let newest = [md.created().ok(), md.modified().ok()].into_iter().flatten().max();
    newest.and_then(|t| now.duration_since(t).ok()).map(|d| d.as_secs()).unwrap_or(0)
}

/// The user's own folder for a type, if it is still usable.
fn custom_dir(o: &Options, cat: &str) -> Option<PathBuf> {
    let p = PathBuf::from(o.dirs.get(cat)?);
    valid_target(&p).ok().map(|_| p)
}

/// A folder files may be sorted into: exists, is a real folder, not a system place, and not
/// Downloads / Desktop themselves (files would be "sorted" into the same place every minute).
fn valid_target(p: &Path) -> Res<()> {
    let bad = || tr("Эту папку выбрать нельзя", "This folder can't be used");
    if !p.is_absolute() || !p.is_dir() || util::is_protected_path(p) || crate::fsops::is_reparse_path(p) {
        return Err(bad());
    }
    let (dl, desk) = roots();
    if [dl, desk].into_iter().flatten().any(|r| r == p) {
        return Err(tr("Выберите другую папку, а не саму «Загрузки» или рабочий стол", "Pick a folder other than Downloads or the Desktop itself"));
    }
    Ok(())
}

/// Move = rename on the same drive; to another drive, copy then remove the original.
fn move_file(from: &Path, to: &Path) -> bool {
    if std::fs::rename(from, to).is_ok() {
        return true;
    }
    if from.parent().and_then(|p| p.components().next()) == to.parent().and_then(|p| p.components().next()) {
        return false; // same drive: rename failed because the file is open — try next time
    }
    if std::fs::copy(from, to).is_err() {
        let _ = std::fs::remove_file(to);
        return false;
    }
    if std::fs::remove_file(from).is_err() {
        let _ = std::fs::remove_file(to);
        return false;
    }
    true
}

/// Sorts one folder. Returns (from, to) for every file that was moved.
fn sort_folder(root: &Path, desktop: bool, delay_secs: u64, o: &Options, keep: &[String]) -> Vec<(String, String)> {
    let mut moves = Vec::new();
    if util::is_protected_path(root) && !is_user_root(root) || crate::fsops::is_reparse_path(root) {
        return moves;
    }
    let Ok(rd) = std::fs::read_dir(root) else { return moves };
    let me = std::env::current_exe().ok();
    let base = target_base(root, desktop);
    let t = SystemTime::now();
    for entry in rd.flatten() {
        let path = entry.path();
        if me.as_deref() == Some(path.as_path()) || keep.contains(&key(&path)) {
            continue;
        }
        let Ok(md) = std::fs::symlink_metadata(&path) else { continue };
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(cat) = decide(&name, md.file_attributes(), md.is_file(), age_of(&md, t), delay_secs, desktop) else { continue };
        if o.off.iter().any(|c| c == cat) {
            continue;
        }
        let dir = custom_dir(o, cat).unwrap_or_else(|| pick_dir(&base, names(cat)));
        if std::fs::create_dir_all(&dir).is_err() || crate::fsops::is_reparse_path(&dir) {
            continue;
        }
        let when = md.created().or_else(|_| md.modified()).unwrap_or(t);
        let to = free_name(&dir, &new_name(&name, cat, o.rename, when));
        if move_file(&path, &to) {
            moves.push((path.to_string_lossy().to_string(), to.to_string_lossy().to_string()));
        }
    }
    moves
}

/// Downloads and Desktop sit inside the user profile, which is_protected_path guards as a whole
/// only at its root; this just makes the intent explicit.
fn is_user_root(p: &Path) -> bool {
    let (d, s) = roots();
    d.as_deref() == Some(p) || s.as_deref() == Some(p)
}

/// One pass over the folders the options ask for; journals and reports what moved.
fn run_pass(app: &AppHandle, data: &Path, force: bool) -> u32 {
    let _g = LOCK.lock();
    let mut s = load(data);
    if !force && !s.options.enabled {
        return 0;
    }
    let delay = if force { 0 } else { u64::from(s.options.delay) * 60 };
    // A put-back file that was since moved, renamed or deleted no longer needs keeping.
    let before = s.keep.len();
    s.keep.retain(|p| Path::new(p).exists());
    if s.keep.len() != before {
        let _ = write_json(&file(data), &s);
    }
    let (dl, desk) = roots();
    let mut total = 0u32;
    for (root, on, is_desk) in [(dl, s.options.downloads, false), (desk, s.options.desktop, true)] {
        let Some(root) = root else { continue };
        if !on {
            continue;
        }
        let moves = sort_folder(&root, is_desk, delay, &s.options, &s.keep);
        if moves.is_empty() {
            continue;
        }
        total += moves.len() as u32;
        journal::add_moves(app, "autosort", &root.to_string_lossy(), moves, MERGE_WINDOW, MAX_MOVES_PER_ENTRY);
    }
    if total > 0 || force {
        s.last_run = now();
        s.last_moved = total;
        s.total_moved += u64::from(total);
        let _ = write_json(&file(data), &s);
    }
    if total > 0 {
        let _ = app.emit("autosort://changed", ());
    }
    total
}

fn state_of(data: &Path) -> SortState {
    let s = load(data);
    let (dl, desk) = roots();
    let p = |o: Option<PathBuf>| o.map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
    SortState {
        options: s.options,
        last_run: s.last_run,
        last_moved: s.last_moved,
        total_moved: s.total_moved,
        downloads_path: p(dl),
        desktop_path: p(desk),
    }
}

fn data_of(app: &AppHandle) -> PathBuf {
    app.state::<AppState>().data_dir.clone()
}

/// Background loop: one pass a minute while the app runs.
pub fn start(app: AppHandle) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(15));
        let data = data_of(&app);
        loop {
            run_pass(&app, &data, false);
            std::thread::sleep(Duration::from_secs(60));
        }
    });
}

/// "Put back": each file returns to its old place (a free name if that one is taken now).
/// The file must start in Downloads / Desktop; it is then remembered, so the next pass
/// doesn't sort it away again.
pub fn undo_moves(data: &Path, moves: &[(String, String)]) -> Res<()> {
    let _g = LOCK.lock();
    let mut saved = load(data);
    let (dl, desk) = roots();
    let allowed: Vec<PathBuf> = [dl, desk].into_iter().flatten().collect();
    let mut failed = 0usize;
    for (from, to) in moves {
        let (from, to) = (PathBuf::from(from), PathBuf::from(to));
        // A file goes back only into Downloads / Desktop, and only a real file is taken.
        let ok_paths = from.parent().is_some_and(|p| allowed.iter().any(|r| r == p))
            && to.is_absolute()
            && !util::is_protected_path(&to)
            && !crate::fsops::is_reparse_path(&to)
            && std::fs::symlink_metadata(&to).is_ok_and(|m| m.is_file());
        if !ok_paths {
            failed += 1;
            continue;
        }
        let (Some(dir), Some(name)) = (from.parent(), from.file_name()) else {
            failed += 1;
            continue;
        };
        let dest = free_name(dir, &name.to_string_lossy());
        if move_file(&to, &dest) {
            saved.keep.push(key(&dest));
        } else {
            failed += 1;
        }
    }
    let _ = write_json(&file(data), &saved);
    if failed == moves.len() && failed > 0 {
        return Err(tr("Файлы уже перемещены или удалены", "The files were already moved or deleted"));
    }
    Ok(())
}

// ---------- commands ----------

#[tauri::command]
pub async fn autosort_get(app: AppHandle) -> Res<SortState> {
    util::blocking(move || Ok(state_of(&data_of(&app)))).await
}

#[tauri::command]
pub async fn autosort_set(app: AppHandle, options: Options) -> Res<SortState> {
    util::blocking(move || {
        let data = data_of(&app);
        {
            let _g = LOCK.lock();
            let mut s = load(&data);
            let mut o = options;
            if !DELAYS.contains(&o.delay) {
                o.delay = 60;
            }
            o.off.retain(|c| CATS.contains(&c.as_str()));
            o.dirs.retain(|c, p| CATS.contains(&c.as_str()) && !p.trim().is_empty());
            // A newly chosen folder must be usable; one that was fine before and is gone now
            // (drive unplugged) stays saved and simply isn't used until it's back.
            for (c, p) in &o.dirs {
                if s.options.dirs.get(c) != Some(p) {
                    valid_target(Path::new(p))?;
                }
            }
            s.options = o;
            write_json(&file(&data), &s)?;
        }
        Ok(state_of(&data))
    })
    .await
}

/// "Sort now": ignores the delay (but still skips files younger than two minutes).
#[tauri::command]
pub async fn autosort_run(app: AppHandle) -> Res<SortState> {
    util::blocking(move || {
        let data = data_of(&app);
        run_pass(&app, &data, true);
        Ok(state_of(&data))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: u64 = 3600;

    #[test]
    fn decides_by_type_and_age() {
        assert_eq!(decide("report.pdf", 0, true, H, 0, false), Some("documents"));
        assert_eq!(decide("Setup.EXE", 0, true, H, 0, false), Some("installers"));
        assert_eq!(decide("data.xyz", 0, true, H, 0, false), Some("other"));
        assert_eq!(decide("noext", 0, true, H, 0, false), Some("other"));
        // too fresh: under two minutes, or under the chosen delay
        assert_eq!(decide("a.pdf", 0, true, 60, 0, false), None);
        assert_eq!(decide("a.pdf", 0, true, H, 2 * H, false), None);
    }

    #[test]
    fn leaves_what_must_stay() {
        assert_eq!(decide("folder", 0, false, H, 0, false), None);
        assert_eq!(decide("Chrome.lnk", 0, true, H, 0, true), None);
        assert_eq!(decide("site.url", 0, true, H, 0, true), None);
        assert_eq!(decide("desktop.ini", 0, true, H, 0, true), None);
        assert_eq!(decide("~$report.docx", 0, true, H, 0, false), None);
        assert_eq!(decide("big.zip.crdownload", 0, true, H, 0, false), None);
        assert_eq!(decide("x.part", 0, true, H, 0, false), None);
        assert_eq!(decide("hidden.pdf", FILE_ATTRIBUTE_HIDDEN, true, H, 0, false), None);
        assert_eq!(decide("StepMaster.exe", 0, true, H, 0, false), None);
    }

    #[test]
    fn spots_meaningless_names() {
        for n in ["IMG_20241203_123456", "1701234567890", "photo_2024-12-03_10-15-22", "DSC0001", "PXL_20240101_101010123",
                  "9f86d081884c7d65", "3fa85f64-5717-4562-b3fc-2c963f66afa6", "VID-20240101-WA0003", "image (1234)"] {
            assert!(is_meaningless(n), "{n}");
        }
        for n in ["report2024", "Cyberpunk2077", "Отчёт 2024-12-01", "Screenshot 2024-12-03 101522", "x64", "setup", "Invoice 12345", "beef"] {
            assert!(!is_meaningless(n), "{n}");
        }
    }

    #[test]
    fn renames_only_meaningless() {
        let t = SystemTime::now();
        assert_eq!(new_name("report.pdf", "documents", true, t), "report.pdf");
        assert_eq!(new_name("IMG_1234.JPG", "pictures", false, t), "IMG_1234.JPG");
        let n = new_name("IMG_20241203_123456.JPG", "pictures", true, t);
        assert!(n.ends_with(".jpg") && n.len() > 20, "{n}");
    }

    #[test]
    fn sorts_a_folder_and_avoids_name_clashes() {
        let root = std::env::temp_dir().join(format!("sm-autosort-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("keep")).unwrap();
        for n in ["a.pdf", "b.jpg", "c.lnk", "d.zip.crdownload"] {
            std::fs::write(root.join(n), b"x").unwrap();
        }
        // "a.pdf" already exists in Documents: the moved one must not overwrite it.
        let docs = pick_dir(&root, names("documents"));
        std::fs::create_dir_all(&docs).unwrap();
        std::fs::write(docs.join("a.pdf"), b"old").unwrap();

        // The files were just created: a normal pass leaves them alone…
        assert!(sort_folder(&root, false, 0, &Options::default(), &[]).is_empty());
        // …so test the move itself with the age check satisfied.
        let t = SystemTime::now() + Duration::from_secs(10 * 60);
        let mut moved = Vec::new();
        for e in std::fs::read_dir(&root).unwrap().flatten() {
            let md = std::fs::symlink_metadata(e.path()).unwrap();
            let name = e.file_name().to_string_lossy().to_string();
            if let Some(cat) = decide(&name, md.file_attributes(), md.is_file(), age_of(&md, t), 0, false) {
                let dir = pick_dir(&root, names(cat));
                std::fs::create_dir_all(&dir).unwrap();
                let to = free_name(&dir, &name);
                std::fs::rename(e.path(), &to).unwrap();
                moved.push(to);
            }
        }
        assert_eq!(moved.len(), 2);
        assert_eq!(std::fs::read(docs.join("a.pdf")).unwrap(), b"old");
        assert!(docs.join("a (2).pdf").is_file());
        assert!(root.join("c.lnk").is_file());
        assert!(root.join("d.zip.crdownload").is_file());
        assert!(root.join("keep").is_dir());
        let _ = std::fs::remove_dir_all(&root);
    }
}
