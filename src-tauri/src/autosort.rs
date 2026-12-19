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
use std::collections::{BTreeMap, HashSet};
use std::io::ErrorKind;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager};

const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
/// The background loop never touches younger files. Manual runs still exclude active writers.
const MIN_AGE: u64 = 120;
/// Delays the user can pick, in minutes.
const DELAYS: [u32; 4] = [0, 60, 1440, 10080];
/// One journal row collects the moves of this many seconds, so it isn't one row per file.
const MERGE_WINDOW: u64 = 6 * 3600;
const MAX_MOVES_PER_ENTRY: usize = 2000;

/// Serializes the background loop, "Sort now" and option changes.
static LOCK: Mutex<()> = Mutex::new(());
static LAST_ERROR: Mutex<Option<String>> = Mutex::new(None);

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
    /// Type -> "files from this site go to this sub-folder" rules, checked in order.
    pub sources: BTreeMap<String, Vec<SourceRule>>,
    /// Types whose files get a sub-folder per site on their own (Documents\gosuslugi.ru).
    pub by_site: Vec<String>,
    /// Pictures / videos / music / documents go to the Windows folders of the same name
    /// (Изображения, Видео…) instead of sub-folders of Downloads.
    pub windows_folders: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SourceRule {
    /// Site key from sites::normalize ("pinterest.com", "pinterest", "telegram").
    pub site: String,
    /// Sub-folder name inside the type's folder.
    pub folder: String,
}

impl Default for Options {
    fn default() -> Self {
        Self { enabled: false, downloads: true, desktop: false, delay: 0, rename: true, off: Vec::new(), dirs: BTreeMap::new(), sources: BTreeMap::new(), by_site: Vec::new(), windows_folders: true }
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
    let s = p.to_string_lossy().replace('/', "\\");
    s.strip_prefix(r"\\?\").unwrap_or(&s).trim_end_matches('\\').to_lowercase()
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
    /// Type -> its Windows folder (Изображения…), for the four types that have one.
    pub win_dirs: BTreeMap<String, String>,
    /// Explicitly chosen folders which are currently unavailable. Never silently reroute these.
    pub unavailable_dirs: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn file(data: &Path) -> PathBuf {
    data.join("autosort.json")
}

fn load(data: &Path) -> Res<Saved> {
    let mut s: Saved = match std::fs::read_to_string(file(data)) {
        Ok(text) => serde_json::from_str(&text).map_err(|_| tr(
            "Не удалось прочитать настройки сортировки. Файл оставлен без изменений.",
            "Cannot read the sorting settings. The file was left unchanged.",
        ))?,
        Err(e) if e.kind() == ErrorKind::NotFound => Saved::default(),
        Err(e) => return Err(e.to_string()),
    };
    if !DELAYS.contains(&s.options.delay) {
        s.options.delay = 0;
    }
    Ok(s)
}

fn save(data: &Path, s: &Saved) -> Res<()> {
    write_json(&file(data), s)
        .map_err(|e| format!("{} {e}", tr("Не удалось сохранить настройки сортировки.", "Could not save the sorting settings.")))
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
fn decide(name: &str, attrs: u32, is_file: bool, age: u64, delay_secs: u64, manual: bool) -> Option<&'static str> {
    if !is_file || attrs & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM | FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return None;
    }
    if !manual && age < MIN_AGE.max(delay_secs) {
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
    Some(cat)
}

/// "name.ext" → "name (2).ext", "name (3).ext"… until the name is free.
fn free_name(dir: &Path, name: &str, reserved: &mut HashSet<String>) -> Option<PathBuf> {
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (name, String::new()),
    };
    for i in 1..=10_000 {
        let p = if i == 1 { dir.join(name) } else { dir.join(format!("{stem} ({i}){ext}")) };
        let k = key(&p);
        if !reserved.contains(&k) && matches!(std::fs::symlink_metadata(&p), Err(e) if e.kind() == ErrorKind::NotFound) {
            reserved.insert(k);
            return Some(p);
        }
    }
    None
}

fn age_of(md: &std::fs::Metadata, now: SystemTime) -> u64 {
    // The newer of "created" and "changed": a download keeps the server's date as "changed"
    // sometimes, but "created" is always when it landed here.
    let newest = [md.created().ok(), md.modified().ok()].into_iter().flatten().max();
    newest.and_then(|t| now.duration_since(t).ok()).map(|d| d.as_secs()).unwrap_or(0)
}

const MEDIA: [(&str, &str, &str); 4] = [
    ("pictures", "My Pictures", "Pictures"),
    ("videos", "My Video", "Videos"),
    ("audio", "My Music", "Music"),
    ("documents", "Personal", "Documents"),
];

/// The protected-path rule guards the roots of these folders against deletion as well.
/// The exception here is only for the exact default folder in its intended role. A redirected
/// registry value pointing to a different protected folder never gains the exception.
fn profile_folder(p: &Path, name: &str) -> bool {
    util::env_path("USERPROFILE").is_some_and(|home| key(&home.join(name)) == key(p))
}

/// No UNC, device paths, junctions, parent traversals or short-name aliases of protected paths.
fn real_dir(p: &Path) -> bool {
    use std::path::{Component, Prefix};
    p.is_absolute()
        && matches!(p.components().next(), Some(Component::Prefix(c)) if matches!(c.kind(), Prefix::Disk(_)))
        && !p.components().any(|c| matches!(c, Component::ParentDir))
        && p.ancestors().all(|d| !crate::fsops::is_reparse_path(d))
        && p.is_dir()
        && std::fs::canonicalize(p).is_ok_and(|real| key(&real) == key(p))
}

fn safe_source(p: &Path) -> bool {
    real_dir(p) && (!util::is_protected_path(p) || profile_folder(p, "Downloads") || profile_folder(p, "Desktop"))
}

fn valid_target(p: &Path) -> Res<()> {
    let media_root = || MEDIA.iter().any(|(_, value, name)| {
        profile_folder(p, name) && known_folder(value, name).is_some_and(|d| key(&d) == key(p))
    });
    if !real_dir(p) || (util::is_protected_path(p) && !media_root()) {
        return Err(tr("Эту папку выбрать нельзя", "This folder can't be used"));
    }
    let (dl, desk) = roots();
    let tg = dl.as_deref().map(telegram_dir);
    if [dl, desk, tg].into_iter().flatten().any(|r| key(&r) == key(p)) {
        return Err(tr("Выберите папку за пределами корня сортировки", "Choose a different folder from the sorting source"));
    }
    Ok(())
}

fn windows_dir(cat: &str) -> Option<PathBuf> {
    let (_, value, name) = MEDIA.iter().find(|(c, _, _)| *c == cat)?;
    known_folder(value, name).filter(|p| valid_target(p).is_ok())
}

/// Explicit paths take precedence even when their drive is offline. Only automatically
/// generated subfolders may be created, one checked path component at a time.
fn type_dir(o: &Options, cat: &str, base: &Path) -> Option<PathBuf> {
    if let Some(custom) = o.dirs.get(cat) {
        let p = PathBuf::from(custom);
        return valid_target(&p).ok().map(|_| p);
    }
    if o.windows_folders {
        if let Some(p) = windows_dir(cat) {
            return Some(p);
        }
    }
    Some(pick_dir(base, names(cat)))
}

fn ensure_subdir(p: &Path) -> bool {
    if !p.exists() && p.parent().is_some_and(real_dir) {
        let _ = std::fs::create_dir(p);
    }
    valid_target(p).is_ok()
}

/// Never replace an existing file, even if it appeared after planning. Keep a read handle
/// that denies shared writes until the Windows move completes (including cross-volume copies).
fn move_file(from: &Path, to: &Path) -> bool {
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, MOVEFILE_COPY_ALLOWED, MOVEFILE_WRITE_THROUGH,
    };
    if !from.parent().is_some_and(real_dir) || !to.parent().is_some_and(real_dir)
        || util::is_protected_path(from) || util::is_protected_path(to) {
        return false;
    }
    let Ok(guard) = std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(from) else { return false };
    if !guard.metadata().is_ok_and(|m| m.is_file() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0) {
        return false;
    }
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let (src, dst) = (wide(from), wide(to));
    let ok = unsafe { MoveFileExW(src.as_ptr(), dst.as_ptr(), MOVEFILE_COPY_ALLOWED | MOVEFILE_WRITE_THROUGH) } != 0;
    drop(guard);
    // MoveFileEx can report a successful copy when Windows could not remove the original.
    ok && (from.components().next() == to.components().next() || !from.exists())
}

/// Telegram Desktop saves into its own folder inside Downloads and leaves no address on files.
// shortcut: only the default Telegram folder is known; a custom one in Telegram's settings isn't.
fn telegram_dir(downloads: &Path) -> PathBuf {
    downloads.join("Telegram Desktop")
}

/// Is any rule (or "by site") interested in Telegram files? Otherwise that folder is left alone.
fn wants_telegram(o: &Options) -> bool {
    let on = |c: &String| !o.off.contains(c);
    o.by_site.iter().any(on) || o.sources.iter().any(|(c, rules)| on(c) && rules.iter().any(|r| r.site == crate::sites::TELEGRAM))
}

/// Sub-folder by where the file came from: the first matching rule, else (if this type is
/// sorted by site) the site's own name. None = straight into the type's folder.
fn source_folder(o: &Options, cat: &str, path: &Path, telegram: bool) -> Option<String> {
    let rules = o.sources.get(cat).map(Vec::as_slice).unwrap_or(&[]);
    let auto = o.by_site.iter().any(|c| c == cat);
    if rules.is_empty() && !auto {
        return None; // don't read the file's mark when nothing would use it
    }
    let sites = if telegram { vec![crate::sites::TELEGRAM.to_string()] } else { crate::sites::of_file(path) };
    if let Some(r) = rules.iter().find(|r| sites.iter().any(|s| crate::sites::matches(&r.site, s))) {
        // Checked again here: autosort.json is writable without admin rights, and a name like
        // "..\..\Windows" must never steer an elevated move.
        return crate::sites::folder_name(&r.folder);
    }
    if auto {
        return sites.first().and_then(|s| crate::sites::folder_name(&crate::sites::pretty(s)));
    }
    None
}

/// Plan one folder without moving files until the journal is durable.
/// `base` is where type folders live; `telegram` = this is Telegram's folder: only files a
/// source rule or "by site" claims are moved, the rest stays.
fn sort_folder(root: &Path, base: &Path, manual: bool, telegram: bool, delay_secs: u64, o: &Options, keep: &[String]) -> Vec<(String, String)> {
    let mut moves = Vec::new();
    let mut reserved = HashSet::new();
    let mut dirs = BTreeMap::new();
    if !safe_source(root) {
        return moves;
    }
    let Ok(rd) = std::fs::read_dir(root) else { return moves };
    let me = std::env::current_exe().ok();
    let t = SystemTime::now();
    for entry in rd.flatten() {
        let path = entry.path();
        if me.as_deref() == Some(path.as_path()) || keep.contains(&key(&path)) {
            continue;
        }
        let Ok(md) = std::fs::symlink_metadata(&path) else { continue };
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(cat) = decide(&name, md.file_attributes(), md.is_file(), age_of(&md, t), delay_secs, manual) else { continue };
        if o.off.iter().any(|c| c == cat) {
            continue;
        }
        let sub = source_folder(o, cat, &path, telegram);
        if telegram && sub.is_none() {
            continue;
        }
        // Validate once per type instead of reading the same registry values for each file.
        let Some(dir) = dirs.entry(cat).or_insert_with(|| {
            let dir = type_dir(o, cat, base)?;
            if dir.parent() == Some(base) && !base.exists() && !ensure_subdir(base) { return None; }
            ensure_subdir(&dir).then_some(dir)
        }).as_ref() else { continue };
        let subdir = sub.map(|s| dir.join(s));
        if subdir.as_deref().is_some_and(|p| !ensure_subdir(p)) { continue; }
        let dir = subdir.as_ref().unwrap_or(dir);
        let when = md.created().or_else(|_| md.modified()).unwrap_or(t);
        if let Some(to) = free_name(dir, &new_name(&name, cat, o.rename, when), &mut reserved) {
            moves.push((path.to_string_lossy().to_string(), to.to_string_lossy().to_string()));
        }
    }
    moves
}

/// One pass over the folders the options ask for; journals and reports what moved.
fn sort_pass(data: &Path, force: bool) -> Res<u32> {
    let mut s = load(data)?;
    if !force && !s.options.enabled {
        return Ok(0);
    }
    let delay = if force { 0 } else { u64::from(s.options.delay) * 60 };
    // A put-back file that was since moved, renamed or deleted no longer needs keeping.
    let before = s.keep.len();
    s.keep.retain(|p| Path::new(p).exists());
    if s.keep.len() != before {
        save(data, &s)?;
    }
    let (dl, desk) = roots();
    let mut total = 0u32;
    let mut skipped = 0usize;
    let tg = dl.as_deref().map(telegram_dir).filter(|p| p.is_dir() && !crate::fsops::is_reparse_path(p));
    let tg_on = s.options.downloads && wants_telegram(&s.options);
    // (folder to look in, where type folders go, on, telegram)
    let passes = [
        (dl.clone(), dl.clone(), s.options.downloads, false),
        (desk.clone(), desk.as_deref().map(|d| target_base(d, true)), s.options.desktop, false),
        (tg, dl.clone(), tg_on, true),
    ];
    for (root, base, on, is_tg) in passes {
        if !on || (is_tg && root.is_none()) { continue; }
        let (Some(root), Some(base)) = (root, base) else {
            return Err(tr("Исходная папка недоступна", "Source folder unavailable"));
        };
        if !safe_source(&root) {
            return Err(tr("Проверьте доступ к исходной папке", "Check access to the source folder"));
        }
        let moves = sort_folder(&root, &base, force, is_tg, delay, &s.options, &s.keep);
        if moves.is_empty() {
            continue;
        }
        let planned = moves.len();
        let count = journal::sort_at(data, &root.to_string_lossy(), moves, MERGE_WINDOW, MAX_MOVES_PER_ENTRY, move_file)?;
        total += count as u32;
        skipped += planned - count;
    }
    if total > 0 || force {
        s.last_run = now();
        s.last_moved = total;
        s.total_moved += u64::from(total);
        save(data, &s)?;
    }
    if force && skipped > 0 {
        return Err(tr(&format!("Перемещено: {total}. Заняты или недоступны: {skipped}."),
                      &format!("Moved: {total}. Busy or unavailable: {skipped}.")));
    }
    Ok(total)
}

fn run_pass(app: &AppHandle, data: &Path, force: bool) -> Res<u32> {
    let _g = LOCK.lock();
    let result = sort_pass(data, force);
    let mut last = LAST_ERROR.lock();
    let error = result.as_ref().err().cloned();
    if result.as_ref().is_ok_and(|n| *n > 0) || *last != error {
        *last = error;
        let _ = app.emit("autosort://changed", ());
    }
    result
}

fn state_of(data: &Path) -> Res<SortState> {
    let s = load(data)?;
    let (dl, desk) = roots();
    let p = |o: Option<PathBuf>| o.map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
    Ok(SortState {
        unavailable_dirs: s.options.dirs.iter().filter(|(cat, dir)| !s.options.off.contains(cat) && valid_target(Path::new(dir)).is_err()).map(|(c, _)| c.clone()).collect(),
        last_error: LAST_ERROR.lock().clone(),
        options: s.options,
        last_run: s.last_run,
        last_moved: s.last_moved,
        total_moved: s.total_moved,
        downloads_path: p(dl),
        desktop_path: p(desk),
        win_dirs: CATS.iter().filter_map(|c| windows_dir(c).map(|d| (c.to_string(), d.to_string_lossy().to_string()))).collect(),
    })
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
            let _ = run_pass(&app, &data, false);
            std::thread::sleep(Duration::from_secs(60));
        }
    });
}

/// "Put back": each file returns to its old place (a free name if that one is taken now).
/// The file must start in Downloads / Desktop; it is then remembered, so the next pass
/// doesn't sort it away again.
pub fn undo_moves(data: &Path, id: u64) -> Res<Vec<journal::Entry>> {
    let _g = LOCK.lock();
    let (dl, desk) = roots();
    let tg = dl.as_deref().map(telegram_dir);
    let allowed: Vec<PathBuf> = [dl, desk, tg].into_iter().flatten().filter(|d| safe_source(d)).collect();
    restore_files(data, id, &allowed)
}

fn restore_files(data: &Path, id: u64, allowed: &[PathBuf]) -> Res<Vec<journal::Entry>> {
    let mut saved = load(data)?;
    journal::restore_at(data, id, |moves| {
        let mut reserved = HashSet::new();
        let mut plan = Vec::new();
        for (original, current) in moves {
            let from = Path::new(original);
            let Some(dir) = from.parent().filter(|p| allowed.iter().any(|r| r == p)) else { continue };
            let Some(name) = from.file_name() else { continue };
            if !Path::new(current).is_file() { continue; }
            if let Some(dest) = free_name(dir, &name.to_string_lossy(), &mut reserved) {
                saved.keep.push(key(&dest));
                plan.push((current.clone(), dest.to_string_lossy().into_owned()));
            }
        }
        save(data, &saved)?;
        Ok(plan)
    }, move_file)
}

// ---------- commands ----------

#[tauri::command]
pub async fn autosort_get(app: AppHandle) -> Res<SortState> {
    util::blocking(move || state_of(&data_of(&app))).await
}

#[tauri::command]
pub async fn autosort_set(app: AppHandle, options: Options) -> Res<SortState> {
    util::blocking(move || {
        let data = data_of(&app);
        {
            let _g = LOCK.lock();
            let mut s = load(&data)?;
            let mut o = options;
            if !DELAYS.contains(&o.delay) {
                o.delay = 0;
            }
            o.off.retain(|c| CATS.contains(&c.as_str()));
            o.dirs.retain(|c, p| CATS.contains(&c.as_str()) && !p.trim().is_empty());
            o.by_site.retain(|c| CATS.contains(&c.as_str()));
            o.by_site.dedup();
            // Rules: a real site key, a safe folder name (the site's name when left empty), no
            // duplicates, at most 50 per type.
            o.sources.retain(|c, _| CATS.contains(&c.as_str()));
            for rules in o.sources.values_mut() {
                let mut clean: Vec<SourceRule> = Vec::new();
                for r in rules.drain(..) {
                    let Some(site) = crate::sites::normalize(&r.site) else { continue };
                    let folder = crate::sites::folder_name(&r.folder).or_else(|| crate::sites::folder_name(&crate::sites::pretty(&site)));
                    if let Some(folder) = folder {
                        if clean.len() < 50 && !clean.iter().any(|x| x.site == site) {
                            clean.push(SourceRule { site, folder });
                        }
                    }
                }
                *rules = clean;
            }
            o.sources.retain(|_, r| !r.is_empty());
            // A newly chosen folder must be usable; one that was fine before and is gone now
            // (drive unplugged) stays saved and simply isn't used until it's back.
            for (c, p) in &o.dirs {
                if s.options.dirs.get(c) != Some(p) {
                    valid_target(Path::new(p))?;
                }
            }
            s.options = o;
            save(&data, &s)?;
        }
        state_of(&data)
    })
    .await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteSeen {
    pub site: String,
    pub name: String,
    pub count: u32,
}

/// Sites the user's files came from (Downloads, its sub-folders one level deep, Telegram's
/// folder), most frequent first: one-click suggestions for rules.
#[tauri::command]
pub async fn autosort_sites() -> Res<Vec<SiteSeen>> {
    util::blocking(|| Ok(seen_sites())).await
}

fn seen_sites() -> Vec<SiteSeen> {
    {
        let Some(dl) = roots().0 else { return Vec::new() };
        let mut counts: BTreeMap<String, u32> = BTreeMap::new();
        let mut budget = 2000u32; // a huge Downloads folder must not stall the page
        // Telegram first (it is one entry however many files), then Downloads and the type
        // folders auto-sort made; the user's own folders inside Downloads are not its business.
        let tg = telegram_dir(&dl);
        let mut dirs = vec![tg.clone(), dl.clone()];
        for cat in CATS {
            let (ru, en) = names(cat);
            dirs.extend([dl.join(ru), dl.join(en)]);
        }
        for dir in dirs {
            let telegram = dir == tg;
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            if telegram {
                let n = rd.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_file())).count() as u32;
                if n > 0 {
                    counts.insert(crate::sites::TELEGRAM.into(), n);
                }
                continue;
            }
            for e in rd.flatten() {
                if budget == 0 {
                    break;
                }
                if !e.file_type().is_ok_and(|t| t.is_file()) {
                    continue;
                }
                budget -= 1;
                if let Some(s) = crate::sites::of_file(&e.path()).into_iter().next() {
                    *counts.entry(s).or_default() += 1;
                }
            }
        }
        let mut list: Vec<SiteSeen> = counts.into_iter().map(|(site, count)| SiteSeen { name: crate::sites::pretty(&site), site, count }).collect();
        list.sort_by(|a, b| b.count.cmp(&a.count).then(a.site.cmp(&b.site)));
        list.truncate(12);
        list
    }
}

/// "Sort now": ignores the delay (but still skips files younger than two minutes).
#[tauri::command]
pub async fn autosort_run(app: AppHandle) -> Res<SortState> {
    util::blocking(move || {
        let data = data_of(&app);
        run_pass(&app, &data, true)?;
        state_of(&data)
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

    /// Real Downloads, read only: cargo test --lib real_sites -- --ignored --nocapture
    #[test]
    #[ignore]
    fn real_sites() {
        for s in seen_sites() {
            println!("{} ({}) x{}", s.name, s.site, s.count);
        }
    }

    #[test]
    fn source_rules_pick_the_sub_folder() {
        let p = std::env::temp_dir().join(format!("sm-src-{}.jpg", std::process::id()));
        std::fs::write(&p, b"x").unwrap();
        let mut ads = p.as_os_str().to_os_string();
        ads.push(":Zone.Identifier");
        std::fs::write(&ads, "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://i.pinimg.com/a.jpg\r\n").unwrap();
        let mut o = Options::default();
        assert_eq!(source_folder(&o, "pictures", &p, false), None);
        o.by_site.push("pictures".into());
        assert_eq!(source_folder(&o, "pictures", &p, false).as_deref(), Some("Pinterest"));
        o.sources.insert("pictures".into(), vec![SourceRule { site: "pinterest".into(), folder: "Пины".into() }]);
        assert_eq!(source_folder(&o, "pictures", &p, false).as_deref(), Some("Пины"));
        // A tampered settings file can't point outside the type folder.
        o.sources.insert("pictures".into(), vec![SourceRule { site: "pinterest".into(), folder: "..".into() }]);
        assert_eq!(source_folder(&o, "pictures", &p, false), None);
        o.sources.insert("pictures".into(), vec![SourceRule { site: "pinterest".into(), folder: r"..\..\Windows".into() }]);
        assert_eq!(source_folder(&o, "pictures", &p, false).as_deref(), Some(".. .. Windows"));
        assert_eq!(source_folder(&o, "documents", &p, false), None);
        // Telegram: by folder, and only when someone asks for it.
        assert!(!wants_telegram(&Options::default()));
        o.sources.insert("audio".into(), vec![SourceRule { site: "telegram".into(), folder: "Telegram".into() }]);
        assert!(wants_telegram(&o));
        assert_eq!(source_folder(&o, "audio", &p, true).as_deref(), Some("Telegram"));
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn windows_folders_only_for_four_types() {
        assert!(windows_dir("archives").is_none());
        assert!(windows_dir("installers").is_none());
        let o = Options::default();
        assert!(o.windows_folders && o.delay == 0);
        let base = std::env::temp_dir();
        // Archives stay next to the file even with the option on.
        assert!(type_dir(&o, "archives", &base).unwrap().starts_with(&base));
        // On a normal PC Pictures exists: pictures go there, not into the temp base.
        for (cat, value, name) in MEDIA {
            if let Some(path) = known_folder(value, name).filter(|p| real_dir(p) && profile_folder(p, name)) {
                assert_eq!(windows_dir(cat), Some(path.clone()));
                assert_eq!(type_dir(&o, cat, &base), Some(path));
            }
        }
        let off = Options { windows_folders: false, ..Options::default() };
        assert!(type_dir(&off, "pictures", &base).unwrap().starts_with(&base));
    }

    #[test]
    fn busy_files_and_offline_destinations_stay_put() {
        let root = std::env::temp_dir().join(format!("sm-in-use-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let src = root.join("active.zip");
        let dst = root.join("target.zip");
        let writer = std::fs::File::create(&src).unwrap();
        assert!(!move_file(&src, &dst));
        drop(writer);
        std::fs::write(&dst, b"existing").unwrap();
        assert!(!move_file(&src, &dst));
        assert_eq!(std::fs::read(&dst).unwrap(), b"existing");
        let mut o = Options::default();
        o.dirs.insert("archives".into(), root.join("offline").to_string_lossy().into());
        assert!(type_dir(&o, "archives", &root).is_none());
        assert!(sort_folder(&root, &root, true, false, 0, &o, &[]).is_empty());
        assert!(src.exists());
        std::fs::remove_dir_all(root).unwrap();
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
        assert!(sort_folder(&root, &root, false, false, 0, &Options::default(), &[]).is_empty());
        let options = Options { windows_folders: false, ..Options::default() };
        let moved = sort_folder(&root, &root, true, false, 0, &options, &[]);
        let n = journal::sort_at(&root, "downloads", moved.clone(), 60, 2000, move_file).unwrap();
        assert_eq!(n, 2);
        assert_eq!(moved.len(), 2);
        assert_eq!(std::fs::read(docs.join("a.pdf")).unwrap(), b"old");
        assert!(docs.join("a (2).pdf").is_file());
        assert!(root.join("c.lnk").is_file());
        assert!(root.join("d.zip.crdownload").is_file());
        assert!(root.join("keep").is_dir());
        let lost = Path::new(&moved[0].1);
        let parked = root.join("keep/parked");
        std::fs::rename(lost, &parked).unwrap();
        assert!(restore_files(&root, 1, std::slice::from_ref(&root)).is_err());
        assert!(Path::new(&moved[1].0).is_file());
        std::fs::rename(parked, lost).unwrap();
        let list = restore_files(&root, 1, std::slice::from_ref(&root)).unwrap();
        assert!(list[0].reverted);
        assert!(root.join("a.pdf").exists() && root.join("b.jpg").exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
