//! Wallpapers: built-in StepMaster set + the user's own library, set as the desktop background,
//! optional timed rotation (works while StepMaster lives in the tray) and restore of the original.
mod crop;
mod screens;
use crop::Crop;
use screens::{Desktop, Screen, targets, managed};
use crate::settings::write_json;
use crate::util::{self, tr, Res};
use crate::AppState;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager};
use winreg::enums::*;
use winreg::RegKey;

struct Builtin {
    key: &'static str,
    name: &'static str,
    full: &'static [u8],
    thumb: &'static [u8],
}

macro_rules! builtin {
    ($key:literal, $name:literal) => {
        Builtin {
            key: $key,
            name: $name,
            full: include_bytes!(concat!("../../assets/wallpapers/", $key, ".jpg")),
            thumb: include_bytes!(concat!("../../assets/wallpapers/", $key, ".thumb.jpg")),
        }
    };
}

const BUILTIN: &[Builtin] = &[
    builtin!("snow", "Snow"),
    builtin!("cat", "Cat"),
    builtin!("iceberg", "Iceberg"),
    builtin!("pinky", "Pinky"),
    builtin!("backrooms", "Backrooms"),
    builtin!("vi", "VI"),
    builtin!("win10", "10"),
    builtin!("win7", "7"),
    builtin!("xp", "XP"),
    builtin!("win11", "11"),
];

/// Formats accepted when adding; jpg/png/bmp are kept as is, the rest is converted to jpg.
const IMPORT_EXT: &[&str] = &["jpg", "jpeg", "jfif", "png", "bmp", "webp", "gif"];
const STORED_EXT: &[&str] = &["jpg", "png", "bmp"];
const MAX_IMPORT: u64 = 200 * 1024 * 1024;
const FITS: &[&str] = &["fill", "fit", "stretch", "center", "tile", "span"];
const SOURCES: &[&str] = &["all", "mine", "builtin"];
const DESKTOP: &str = r"Control Panel\Desktop";

/// Serializes every read-modify-write of wallpaper.json (UI commands + rotation thread).
static LOCK: Mutex<()> = Mutex::new(());
static ROTATION_ERROR: Mutex<Option<String>> = Mutex::new(None);

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Options {
    pub monitor: String,
    pub fit: String,
    pub auto: bool,
    /// Minutes between changes; 0 = once at Windows sign-in.
    pub interval: u32,
    pub shuffle: bool,
    pub source: String,
    pub pause_on_battery: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self { monitor: String::new(), fit: "fill".into(), auto: false, interval: 60, shuffle: true, source: "all".into(), pause_on_battery: false }
    }
}

#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(rename_all = "camelCase", default)]
struct Saved {
    crops: HashMap<String, Crop>,
    screens: HashMap<String, Previous>,
    options: Options,
    last_change: u64,
    last_id: Option<String>,
    solid: Option<u32>,
    /// Library file name -> name shown to the user (the original file name).
    names: HashMap<String, String>,
    /// The wallpaper that was on the desktop when StepMaster started ("Restore" puts it back).
    previous: Option<Previous>,
}

#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(rename_all = "camelCase", default)]
struct Previous {
    path: String,
    backup: Option<String>,
    style: Option<String>,
    tile: Option<String>,
    color: Option<u32>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    id: String,
    name: String,
    builtin: bool,
    path: String,
    thumb: String,
    width: u32,
    height: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WallState {
    crops: HashMap<String, Crop>,
    monitors: Vec<Screen>,
    builtin: Vec<Item>,
    mine: Vec<Item>,
    current: Option<String>,
    options: Options,
    can_restore: bool,
    color: Option<String>,
    is_laptop: bool,
    paused: bool,
    rotation_error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddResult {
    state: WallState,
    added: u32,
    duplicates: u32,
    failed: Vec<String>,
}

// ---------- storage ----------

fn root(data: &Path) -> PathBuf {
    data.join("wallpapers")
}
fn lib_dir(data: &Path) -> PathBuf {
    root(data).join("library")
}
fn thumbs_dir(data: &Path) -> PathBuf {
    root(data).join("thumbs")
}
fn state_path(data: &Path) -> PathBuf {
    data.join("wallpaper.json")
}

fn load(data: &Path) -> Res<Saved> {
    match fs::read_to_string(state_path(data)) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| format!("wallpaper.json: {e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Saved::default()),
        Err(e) => Err(e.to_string()),
    }
}

fn save(data: &Path, s: &Saved) -> Res<()> {
    write_json(&state_path(data), s)
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn data_of(app: &AppHandle) -> PathBuf {
    app.state::<AppState>().data_dir.clone()
}

/// Writes the embedded wallpapers to disk (Windows needs a file path) if missing or changed.
fn ensure_builtin(data: &Path) -> Res<()> {
    let dir = root(data).join("builtin");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    for b in BUILTIN {
        for (file, bytes) in [(format!("{}.jpg", b.key), b.full), (format!("{}.thumb.jpg", b.key), b.thumb)] {
            let p = dir.join(file);
            let same = fs::metadata(&p).map(|m| m.len() == bytes.len() as u64).unwrap_or(false);
            if !same {
                fs::write(&p, bytes).map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}

fn dims(p: &Path) -> (u32, u32) {
    image::image_dimensions(p).unwrap_or((0, 0))
}

fn builtin_items(data: &Path) -> Vec<Item> {
    let dir = root(data).join("builtin");
    BUILTIN
        .iter()
        .map(|b| {
            let path = dir.join(format!("{}.jpg", b.key));
            let (width, height) = dims(&path);
            Item {
                id: format!("b:{}", b.key),
                name: b.name.into(),
                builtin: true,
                path: path.to_string_lossy().into(),
                thumb: data_url(&dir.join(format!("{}.thumb.jpg", b.key))),
                width,
                height,
            }
        })
        .collect()
}

/// The page cannot read local files, so pictures travel as data URLs.
fn data_url(p: &Path) -> String {
    use base64::Engine;
    let mime = match p.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref() {
        Some("png") => "image/png",
        Some("bmp") => "image/bmp",
        _ => "image/jpeg",
    };
    match fs::read(p) {
        Ok(b) => format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(b)),
        Err(_) => String::new(),
    }
}

fn stored_ext(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).map(|e| STORED_EXT.contains(&e.to_ascii_lowercase().as_str())).unwrap_or(false)
}

fn make_thumb(img: &image::DynamicImage, dst: &Path) -> Res<()> {
    let t = img.thumbnail(640, 640).to_rgb8();
    let mut out = fs::File::create(dst).map_err(|e| e.to_string())?;
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 84).encode_image(&t).map_err(|e| e.to_string())
}

fn library_files(data: &Path) -> Vec<PathBuf> {
    let lib = lib_dir(data);
    let Ok(rd) = fs::read_dir(&lib) else { return vec![] };
    let mut files: Vec<(SystemTime, PathBuf)> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && stored_ext(p) && !crate::fsops::is_reparse_path(p))
        .map(|p| (fs::metadata(&p).and_then(|m| m.modified()).unwrap_or(UNIX_EPOCH), p))
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    files.into_iter().map(|(_, p)| p).collect()
}

/// User library, newest first. Missing thumbnails are rebuilt; unreadable files are skipped.
fn mine_items(data: &Path, names: &HashMap<String, String>) -> Vec<Item> {
    let thumbs = thumbs_dir(data);
    library_files(data)
        .into_iter()
        .filter_map(|p| {
            let file = p.file_name()?.to_string_lossy().to_string();
            let stem = p.file_stem()?.to_string_lossy().to_string();
            let thumb = thumbs.join(format!("{stem}.jpg"));
            if !thumb.is_file() {
                let img = image::open(&p).ok()?;
                let _ = fs::create_dir_all(&thumbs);
                make_thumb(&img, &thumb).ok()?;
            }
            let (width, height) = dims(&p);
            Some(Item {
                id: format!("u:{file}"),
                name: names.get(&file).cloned().unwrap_or(stem),
                builtin: false,
                path: p.to_string_lossy().into(),
                thumb: data_url(&thumb),
                width,
                height,
            })
        })
        .collect()
}

/// Library file names are ours ("<hash>.<ext>"): no separators, no "..".
fn valid_file(name: &str) -> bool {
    !name.is_empty()
        && name.len() < 100
        && !name.contains(['/', '\\', ':'])
        && !name.starts_with('.')
        && !name.contains("..")
        && stored_ext(Path::new(name))
}

fn resolve(data: &Path, id: &str) -> Res<PathBuf> {
    let missing = || tr("Обои не найдены", "Wallpaper not found");
    let p = if let Some(key) = id.strip_prefix("b:") {
        let b = BUILTIN.iter().find(|b| b.key == key).ok_or_else(missing)?;
        ensure_builtin(data)?;
        root(data).join("builtin").join(format!("{}.jpg", b.key))
    } else if let Some(file) = id.strip_prefix("u:") {
        if !valid_file(file) {
            return Err(missing());
        }
        lib_dir(data).join(file)
    } else {
        return Err(missing());
    };
    if p.is_file() {
        Ok(p)
    } else {
        Err(missing())
    }
}

fn same_path(a: &str, b: &str) -> bool {
    !a.is_empty() && a.replace('/', "\\").eq_ignore_ascii_case(&b.replace('/', "\\"))
}

fn build_state(data: &Path, s: &Saved) -> Res<WallState> {
    ensure_builtin(data)?;
    let builtin = builtin_items(data);
    let mine = mine_items(data, &s.names);
    let monitors = Desktop::open().map(|d| d.list).unwrap_or_default();
    let chosen = targets(&monitors, &s.options.monitor).unwrap_or_default();
    let cur = if monitors.is_empty() && s.options.monitor.is_empty() {
        Some(spi_get()?)
    } else {
        chosen.first().filter(|m| chosen.iter().all(|n| n.path == m.path)).map(|m| m.path.clone())
    };
    let current = builtin.iter().chain(mine.iter()).find(|item| {
        let source = Path::new(&item.path);
        let matches = |path: &str| crop::current(data, source, s, path);
        if chosen.is_empty() {
            cur.as_deref().is_some_and(matches)
        } else {
            chosen.iter().all(|m| matches(&m.path))
        }
    }).map(|item| item.id.clone());
    let color = cur.as_deref().filter(|p| p.is_empty()).map(|_| color_hex(desktop_color()));
    let can_restore = if monitors.is_empty() {
        s.previous.is_some() && (current.is_some() || cur.is_some_and(|p| owns_solid(s, &p)))
    } else {
        chosen.iter().any(|m| (s.previous.is_some() || s.screens.contains_key(&m.id)) && managed(data, s, m))
    };
    Ok(WallState {
        crops: s.crops.clone(),
        monitors,
        builtin, mine, current, options: s.options.clone(), can_restore, color,
        is_laptop: crate::games::is_laptop(),
        paused: s.options.auto && s.options.pause_on_battery && on_battery(),
        rotation_error: ROTATION_ERROR.lock().clone(),
    })
}

// ---------- Windows ----------

fn spi_get() -> Res<String> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETDESKWALLPAPER};
    let mut buf = [0u16; 1024];
    let ok = unsafe { SystemParametersInfoW(SPI_GETDESKWALLPAPER, buf.len() as u32, buf.as_mut_ptr().cast(), 0) };
    if ok == 0 {
        return Err(tr("Не удалось определить текущий фон", "Could not read the desktop background"));
    }
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Ok(String::from_utf16_lossy(&buf[..n]))
}

fn spi_set(path: &str) -> Res<()> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE, SPI_SETDESKWALLPAPER,
    };
    let mut w: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let ok = unsafe { SystemParametersInfoW(SPI_SETDESKWALLPAPER, 0, w.as_mut_ptr().cast(), SPIF_UPDATEINIFILE | SPIF_SENDCHANGE) };
    if ok == 0 {
        Err(tr("Windows не дал поменять обои", "Windows refused to change the wallpaper"))
    } else {
        Ok(())
    }
}

/// Registry values Windows uses for the picture position: (WallpaperStyle, TileWallpaper).
fn fit_values(fit: &str) -> (&'static str, &'static str) {
    match fit {
        "fit" => ("6", "0"),
        "stretch" => ("2", "0"),
        "center" => ("0", "0"),
        "tile" => ("0", "1"),
        "span" => ("22", "0"),
        _ => ("10", "0"),
    }
}

fn set_style(style: &str, tile: &str) -> Res<()> {
    let k = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(DESKTOP, KEY_SET_VALUE)
        .map_err(|e| e.to_string())?;
    k.set_value("WallpaperStyle", &style.to_string()).map_err(|e| e.to_string())?;
    k.set_value("TileWallpaper", &tile.to_string()).map_err(|e| e.to_string())
}

// Windows COLORREF uses little-endian RGB, the picker sends #RRGGBB.
fn parse_color(hex: &str) -> Res<u32> {
    let bad = || tr("Выберите цвет в формате #RRGGBB", "Choose a color in #RRGGBB format");
    let digits = hex.strip_prefix('#').filter(|v| v.len() == 6 && v.bytes().all(|c| c.is_ascii_hexdigit())).ok_or_else(bad)?;
    Ok(u32::from_str_radix(digits, 16).map_err(|_| bad())?.swap_bytes() >> 8)
}

fn color_hex(rgb: u32) -> String {
    format!("#{:06X}", rgb.swap_bytes() >> 8)
}

fn desktop_color() -> u32 {
    use windows_sys::Win32::Graphics::Gdi::{GetSysColor, COLOR_DESKTOP};
    unsafe { GetSysColor(COLOR_DESKTOP) }
}

fn set_color(rgb: u32) -> Res<()> {
    use windows_sys::Win32::Graphics::Gdi::{SetSysColors, COLOR_DESKTOP};
    let [r, g, b, _] = rgb.to_le_bytes();
    let k = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(r"Control Panel\Colors", KEY_SET_VALUE)
        .map_err(|e| e.to_string())?;
    // SetSysColors updates the running session. Remember the choice at the next sign-in too.
    if unsafe { SetSysColors(1, &COLOR_DESKTOP, &rgb) } == 0 {
        return Err(tr("Не удалось изменить цвет фона", "Could not set the background color"));
    }
    k.set_value("Background", &format!("{r} {g} {b}")).map_err(|e| e.to_string())
}

fn is_ours(data: &Path, p: &str) -> bool {
    let root = root(data).to_string_lossy().to_lowercase().replace('/', "\\");
    p.to_lowercase().replace('/', "\\").starts_with(&(root + "\\"))
}

fn owns_solid(s: &Saved, path: &str) -> bool {
    path.is_empty() && s.solid.is_some_and(|c| c == desktop_color())
}

fn snapshot() -> Res<Previous> {
    let k = RegKey::predef(HKEY_CURRENT_USER).open_subkey(DESKTOP).map_err(|e| e.to_string())?;
    Ok(Previous {
        path: spi_get()?,
        style: k.get_value("WallpaperStyle").ok(),
        tile: k.get_value("TileWallpaper").ok(),
        color: Some(desktop_color()),
        backup: None,
    })
}

// Capture immediately before a change. Windows may have replaced its wallpaper while
// StepMaster was open. Never replace the old backup before the new snapshot is durable.
fn remember(data: &Path, s: &mut Saved, current: &Previous) -> Res<()> {
    if s.previous.is_some() && (is_ours(data, &current.path) || owns_solid(s, &current.path)) {
        return Ok(());
    }
    s.previous = Some(backup(data, current)?);
    save(data, s)
}

fn backup(data: &Path, current: &Previous) -> Res<Previous> {
    let mut previous = current.clone();
    if !current.path.is_empty() {
        let src = Path::new(&current.path);
        let ext = src.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase)
            .filter(|e| IMPORT_EXT.contains(&e.as_str())).unwrap_or_else(|| "jpg".into());
        let dir = root(data).join("kept");
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let dst = dir.join(format!("previous-{}.{ext}", seed()));
        fs::copy(src, &dst).map_err(|e| format!("{}: {e}", tr("Не удалось сохранить прежние обои", "Could not back up the current wallpaper")))?;
        previous.backup = Some(dst.to_string_lossy().into());
    }
    Ok(previous)
}

fn apply_desktop(target: &Previous) -> Res<()> {
    let (style, tile) = fit_values("fill");
    set_style(target.style.as_deref().unwrap_or(style), target.tile.as_deref().unwrap_or(tile))?;
    if let Some(color) = target.color.filter(|&c| c != desktop_color()) {
        set_color(color)?;
    }
    spi_set(&target.path)
}

// If Windows refuses a change or saving the final state fails, put the live desktop back.
fn change(data: &Path, s: &Saved, before: &Previous, target: &Previous) -> Res<()> {
    if let Err(e) = apply_desktop(target).and_then(|_| save(data, s)) {
        return match apply_desktop(before) {
            Ok(()) => Err(e),
            Err(rollback) => Err(format!("{e}. {}: {rollback}", tr("Не удалось вернуть фон", "Failed to restore background"))),
        };
    }
    *ROTATION_ERROR.lock() = None;
    sweep(data, s);
    Ok(())
}

/// Discard obsolete backups and rendered frames, keeping every active screen.
fn sweep(data: &Path, s: &Saved) {
    let Ok(cur) = spi_get() else { return };
    let Ok(desktop) = Desktop::open() else { return };
    for dir in ["history", "kept", "crops"] {
        let folder = root(data).join(dir);
        if folder.ancestors().any(crate::fsops::is_reparse_path) { continue; }
        let Ok(rd) = fs::read_dir(folder) else { continue };
        for f in rd.flatten().map(|e| e.path()) {
            if dir == "crops" && !f.file_name().and_then(|n| n.to_str()).is_some_and(|name| {
                name.ends_with(".png") && name.split('.').next().is_some_and(|stem| {
                    stem.len() == 16 && stem.bytes().all(|c| c.is_ascii_hexdigit())
                })
            }) { continue; }
            let p = f.to_string_lossy().to_string();
            let used = same_path(&p, &cur)
                || desktop.list.iter().any(|m| same_path(&p, &m.path))
                || s.previous.iter().chain(s.screens.values()).any(|h| same_path(&h.path, &p) || h.backup.as_deref().is_some_and(|b| same_path(b, &p)));
            if !used {
                let _ = fs::remove_file(&f);
            }
        }
    }
}

/// Before a library picture is deleted: if "Restore" points to it, keep a copy so Restore still works.
fn keep_if_used(data: &Path, s: &mut Saved, path: &Path) -> Res<()> {
    let p = path.to_string_lossy().to_string();
    let mut uses = s.previous.iter_mut().chain(s.screens.values_mut()).filter(|prev| same_path(&prev.path, &p)).peekable();
    if uses.peek().is_none() { return Ok(()); }
    let dir = root(data).join("kept");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let kept = dir.join(path.file_name().ok_or_else(|| tr("Обои не найдены", "Wallpaper not found"))?);
    fs::copy(path, &kept).map_err(|e| e.to_string())?;
    for prev in uses { prev.path = kept.to_string_lossy().to_string(); }
    Ok(())
}

fn apply(data: &Path, s: &mut Saved, id: &str) -> Res<()> {
    let path = resolve(data, id)?;
    if let Some(d) = screens::multiple(s)? {
        screens::apply_to(data, s, &d, Some((id, &path)), None)?;
        return Ok(());
    }
    let path = if let Some(&c) = id.strip_prefix("u:").and_then(|f| s.crops.get(f)) {
        let d = Desktop::open()?;
        let m = targets(&d.list, &s.options.monitor)?[0];
        crop::rendered(data, &path, c, m.width as u32, m.height as u32)?
    } else { path };
    let before = snapshot()?;
    remember(data, s, &before)?;
    let (style, tile) = fit_values(&s.options.fit);
    let target = Previous {
        path: path.to_string_lossy().into(),
        style: Some(style.into()),
        tile: Some(tile.into()),
        color: if owns_solid(s, &before.path) { s.previous.as_ref().and_then(|p| p.color) } else { None },
        backup: None,
    };
    s.solid = None;
    s.last_id = Some(id.to_string());
    s.last_change = now();
    change(data, s, &before, &target)
}

#[tauri::command]
pub async fn wallpaper_color(app: AppHandle, color: String) -> Res<WallState> {
    util::blocking(move || {
        let color = parse_color(&color)?;
        let data = data_of(&app);
        let _g = LOCK.lock();
        let mut s = load(&data)?;
        if let Some(d) = screens::multiple(&s)? {
            screens::apply_to(&data, &mut s, &d, None, Some(color))?;
            return build_state(&data, &s);
        }
        let before = snapshot()?;
        remember(&data, &mut s, &before)?;
        s.solid = Some(color);
        s.last_id = None;
        s.options.auto = false;
        let target = Previous { path: String::new(), color: Some(color), ..before.clone() };
        change(&data, &s, &before, &target)?;
        build_state(&data, &s)
    }).await
}

// ---------- rotation ----------

/// Next index: in order after `cur`, or random (never the same one twice in a row).
fn pick(n: usize, cur: Option<usize>, shuffle: bool, seed: u64) -> usize {
    if n <= 1 {
        return 0;
    }
    match (shuffle, cur) {
        (false, Some(c)) => (c + 1) % n,
        (false, None) => 0,
        (true, Some(c)) => {
            let i = (seed % (n as u64 - 1)) as usize;
            if i >= c {
                i + 1
            } else {
                i
            }
        }
        (true, None) => (seed % n as u64) as usize,
    }
}

fn seed() -> u64 {
    let n = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let h = blake3::hash(&n.to_le_bytes());
    u64::from_le_bytes(h.as_bytes()[..8].try_into().unwrap_or([0; 8]))
}

fn on_battery() -> bool {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut status: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
    unsafe { GetSystemPowerStatus(&mut status) != 0 && status.ACLineStatus == 0 }
}

fn due(s: &Saved, time: u64, login: bool, battery: bool) -> bool {
    s.options.auto && !(s.options.pause_on_battery && battery)
        && if s.options.interval == 0 { login } else { time.saturating_sub(s.last_change) >= u64::from(s.options.interval) * 60 }
}

fn next(data: &Path, s: &mut Saved) -> Res<()> {
    // Rotation needs only the list of ids. Don't re-encode every thumbnail on each tick.
    let mut ids = Vec::new();
    if s.options.source != "builtin" {
        ids.extend(library_files(data).into_iter().filter_map(|p| Some(format!("u:{}", p.file_name()?.to_str()?))));
    }
    if s.options.source != "mine" {
        ids.extend(BUILTIN.iter().map(|b| format!("b:{}", b.key)));
    }
    if ids.is_empty() {
        return Err(tr("Добавьте свои обои или выберите другую коллекцию", "Add pictures or choose another collection"));
    }
    let mut cur = s.last_id.as_ref().and_then(|last| ids.iter().position(|id| id == last));
    if cur.is_none() && !s.options.monitor.is_empty() {
        let d = Desktop::open()?;
        let active = &targets(&d.list, &s.options.monitor)?[0].path;
        cur = ids.iter().position(|id| {
            let path = if let Some(name) = id.strip_prefix("u:") {
                lib_dir(data).join(name)
            } else {
                root(data).join("builtin").join(format!("{}.jpg", &id[2..]))
            };
            crop::matches(data, &path, active)
        });
    }
    let idx = pick(ids.len(), cur, s.options.shuffle, seed());
    apply(data, s, &ids[idx])
}

/// Only in normal mode. Check the latest options under the same lock as the change,
/// so switching rotation off (or restoring the desktop) wins over a pending tick.
pub fn start(app: AppHandle, at_login: bool) {
    std::thread::spawn(move || {
        let data = data_of(&app);
        let mut login = at_login;
        let mut paused = false;
        std::thread::sleep(Duration::from_secs(5));
        loop {
            let changed = {
                let _g = LOCK.lock();
                let mut changed = false;
                if let Ok(mut s) = load(&data) {
                    let battery = s.options.pause_on_battery && on_battery();
                    let pause = s.options.auto && battery;
                    changed = pause != paused;
                    paused = pause;
                    if due(&s, now(), login, battery) {
                        let error = next(&data, &mut s).err();
                        let mut last = ROTATION_ERROR.lock();
                        changed |= error.is_none() || *last != error;
                        *last = error;
                    }
                    login &= pause && s.options.interval == 0;
                }
                changed
            };
            if changed {
                let _ = app.emit("wallpaper://changed", ());
            }
            std::thread::sleep(Duration::from_secs(30));
        }
    });
}

// ---------- commands ----------

#[tauri::command]
pub async fn wallpaper_state(app: AppHandle) -> Res<WallState> {
    util::blocking(move || {
        let data = data_of(&app);
        let _g = LOCK.lock();
        build_state(&data, &load(&data)?)
    })
    .await
}

/// Big picture for the viewer. Large user photos are shrunk once and cached next to the thumbnails.
#[tauri::command]
pub async fn wallpaper_view(app: AppHandle, id: String) -> Res<String> {
    util::blocking(move || {
        let data = data_of(&app);
        let path = resolve(&data, &id)?;
        let small = fs::metadata(&path).map(|m| m.len() <= 3 * 1024 * 1024).unwrap_or(false);
        let (w, h) = dims(&path);
        if id.starts_with("b:") || (small && w <= 2560 && h <= 2560 && !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("bmp"))) {
            return Ok(data_url(&path));
        }
        let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let view = thumbs_dir(&data).join(format!("{stem}.view.jpg"));
        if !view.is_file() {
            let img = image::open(&path).map_err(|e| e.to_string())?;
            let v = img.thumbnail(2560, 2560).to_rgb8();
            let _ = fs::create_dir_all(thumbs_dir(&data));
            let mut out = fs::File::create(&view).map_err(|e| e.to_string())?;
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90).encode_image(&v).map_err(|e| e.to_string())?;
        }
        Ok(data_url(&view))
    })
    .await
}

#[tauri::command]
pub async fn wallpaper_crop(app: AppHandle, id: String, crop: Option<Crop>, monitor: String) -> Res<WallState> {
    util::blocking(move || {
        let data = data_of(&app);
        let _g = LOCK.lock();
        let mut s = load(&data)?;
        if monitor != s.options.monitor {
            return Err(tr("Выбран другой монитор", "Monitor selection changed"));
        }
        let original = s.crops.clone();
        crop::update(&mut s, &id, crop)?;
        if let Err(e) = apply(&data, &mut s, &id) {
            // Applying a wallpaper can persist a restore point before Windows accepts it.
            let mut saved = load(&data)?;
            if saved.crops != original {
                saved.crops = original;
                save(&data, &saved)?;
            }
            return Err(e);
        }
        build_state(&data, &s)
    }).await
}

#[tauri::command]
pub async fn wallpaper_set(app: AppHandle, id: String) -> Res<WallState> {
    util::blocking(move || {
        let data = data_of(&app);
        let _g = LOCK.lock();
        let mut s = load(&data)?;
        apply(&data, &mut s, &id)?;
        build_state(&data, &s)
    })
    .await
}

#[tauri::command]
pub async fn wallpaper_next(app: AppHandle) -> Res<WallState> {
    util::blocking(move || {
        let data = data_of(&app);
        let _g = LOCK.lock();
        let mut s = load(&data)?;
        next(&data, &mut s)?;
        build_state(&data, &s)
    })
    .await
}

#[tauri::command]
pub async fn wallpaper_options(app: AppHandle, options: Options) -> Res<WallState> {
    util::blocking(move || {
        if !FITS.contains(&options.fit.as_str()) || !SOURCES.contains(&options.source.as_str()) || options.interval > 60 * 24 * 7 {
            return Err(tr("Неверные настройки", "Invalid options"));
        }
        let data = data_of(&app);
        let _g = LOCK.lock();
        let mut s = load(&data)?;
        let switched = s.options.monitor != options.monitor;
        if !options.monitor.is_empty() {
            targets(&Desktop::open()?.list, &options.monitor)?;
            if options.fit == "span" { return Err(tr("Выберите все мониторы", "Select all monitors")); }
        }
        if switched {
            s.last_change = now();
            s.last_id = None;
        }
        let refit = !switched && s.options.fit != options.fit;
        // Turning rotation on (or changing the interval) starts the countdown now, not in the past.
        if options.auto && (!s.options.auto || s.options.interval != options.interval) {
            s.last_change = now();
        }
        if options.auto && options.source == "mine" && library_files(&data).is_empty() {
            return Err(tr("Сначала добавьте свои обои", "Add your pictures first"));
        }
        let current = if refit { build_state(&data, &s)?.current } else { None };
        s.options = options;
        if let Some(id) = current {
            apply(&data, &mut s, &id)?;
        } else {
            save(&data, &s)?;
            *ROTATION_ERROR.lock() = None;
        }
        build_state(&data, &s)
    })
    .await
}

fn import(data: &Path, src: &Path) -> Res<(String, String, bool)> {
    let bad = || tr("Это не картинка", "Not an image");
    let meta = fs::metadata(src).map_err(|e| e.to_string())?;
    let ext = src.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).unwrap_or_default();
    if !meta.is_file() || !IMPORT_EXT.contains(&ext.as_str()) {
        return Err(bad());
    }
    if meta.len() > MAX_IMPORT {
        return Err(tr("Файл слишком большой", "File is too large"));
    }
    let bytes = fs::read(src).map_err(|e| e.to_string())?;
    let format = image::guess_format(&bytes).map_err(|_| bad())?;
    let img = image::load_from_memory_with_format(&bytes, format).map_err(|_| bad())?;
    let hash = blake3::hash(&bytes).to_hex()[..16].to_string();
    let keep = match format {
        image::ImageFormat::Jpeg => Some("jpg"),
        image::ImageFormat::Png => Some("png"),
        image::ImageFormat::Bmp => Some("bmp"),
        _ => None,
    };
    let lib = lib_dir(data);
    let thumbs = thumbs_dir(data);
    fs::create_dir_all(&lib).map_err(|e| e.to_string())?;
    fs::create_dir_all(&thumbs).map_err(|e| e.to_string())?;
    let file = format!("{hash}.{}", keep.unwrap_or("jpg"));
    let dst = lib.join(&file);
    let created = !dst.is_file();
    if !created && thumbs.join(format!("{hash}.jpg")).is_file() {
        return Ok((file, hash, false));
    }
    if created {
        let tmp = lib.join(format!("{hash}.tmp"));
        if keep.is_some() {
            fs::write(&tmp, &bytes).map_err(|e| e.to_string())?;
        } else {
            let mut out = fs::File::create(&tmp).map_err(|e| e.to_string())?;
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 95)
                .encode_image(&img.to_rgb8())
                .map_err(|e| e.to_string())?;
        }
        fs::rename(&tmp, &dst).map_err(|e| e.to_string())?;
    }
    make_thumb(&img, &thumbs.join(format!("{hash}.jpg")))?;
    let name = src.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| hash.clone());
    Ok((file, name, created))
}

const MAX_BATCH: usize = 200;

fn check_batch(count: usize) -> Res<()> {
    if count > MAX_BATCH {
        return Err(tr("За раз можно добавить до 200 изображений", "Select up to 200 images at a time"));
    }
    if count == 0 {
        return Err(tr("Нет поддерживаемых изображений", "No supported images found"));
    }
    Ok(())
}

fn folder_images(dir: &Path) -> Res<Vec<PathBuf>> {
    if !dir.is_absolute() || !dir.is_dir() || crate::fsops::is_reparse_path(dir) {
        return Err(tr("Выберите доступную папку с изображениями", "Choose an accessible image folder"));
    }
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| IMPORT_EXT.contains(&ext.to_lowercase().as_str()))
            && path.is_file() && !crate::fsops::is_reparse_path(&path) {
            files.push(path);
            check_batch(files.len())?;
        }
    }
    check_batch(files.len())?;
    files.sort();
    Ok(files)
}

fn add_images(data: &Path, paths: Vec<PathBuf>) -> Res<AddResult> {
    check_batch(paths.len())?;
    let _g = LOCK.lock();
    let mut s = load(data)?;
    let (mut added, mut duplicates) = (0, 0);
    let mut failed = Vec::new();
    for p in paths {
        match import(data, &p) {
            Ok((file, name, created)) => {
                if created {
                    s.names.insert(file, name);
                    added += 1;
                } else {
                    // A second import must not reset a name edited in the library.
                    s.names.entry(file).or_insert(name);
                    duplicates += 1;
                }
            }
            Err(_) => failed.push(p.file_name().unwrap_or_default().to_string_lossy().to_string()),
        }
    }
    save(data, &s)?;
    Ok(AddResult { state: build_state(data, &s)?, added, duplicates, failed })
}

#[tauri::command]
pub async fn wallpaper_add(app: AppHandle, paths: Vec<String>) -> Res<AddResult> {
    util::blocking(move || add_images(&data_of(&app), paths.into_iter().map(PathBuf::from).collect())).await
}

#[tauri::command]
pub async fn wallpaper_folder(app: AppHandle, path: String) -> Res<AddResult> {
    util::blocking(move || add_images(&data_of(&app), folder_images(Path::new(&path))?)).await
}

/// Renames a picture in "My wallpapers" (only the shown name; the file stays as is).
#[tauri::command]
pub async fn wallpaper_rename(app: AppHandle, id: String, name: String) -> Res<WallState> {
    util::blocking(move || {
        let data = data_of(&app);
        let file = id.strip_prefix("u:").filter(|f| valid_file(f)).ok_or_else(|| tr("Обои не найдены", "Wallpaper not found"))?;
        let name: String = name.trim().chars().filter(|c| !c.is_control()).take(60).collect();
        if name.is_empty() {
            return Err(tr("Имя не может быть пустым", "Name cannot be empty"));
        }
        let _g = LOCK.lock();
        if !lib_dir(&data).join(file).is_file() {
            return Err(tr("Обои не найдены", "Wallpaper not found"));
        }
        let mut s = load(&data)?;
        s.names.insert(file.to_string(), name);
        save(&data, &s)?;
        build_state(&data, &s)
    })
    .await
}

// Check the entire request against the library before touching any file or the desktop.
fn removal_files(data: &Path, ids: &[String]) -> Res<Vec<PathBuf>> {
    let bad = || tr("Обои не найдены", "Wallpaper not found");
    let lib = lib_dir(data);
    if ids.is_empty() || lib.ancestors().any(crate::fsops::is_reparse_path) {
        return Err(bad());
    }
    let available: std::collections::HashSet<_> = library_files(data).into_iter().collect();
    let mut files = std::collections::BTreeSet::new();
    for id in ids {
        let file = id.strip_prefix("u:").filter(|f| valid_file(f)).ok_or_else(bad)?;
        let p = lib.join(file);
        if !available.contains(&p) {
            return Err(bad());
        }
        files.insert(p);
    }
    Ok(files.into_iter().collect())
}

fn remove_copies(data: &Path, s: &mut Saved, files: &[PathBuf]) -> Res<()> {
    let thumbs = thumbs_dir(data);
    let clean_thumbs = !crate::fsops::is_reparse_path(&thumbs);
    for path in files {
        keep_if_used(data, s, path)?;
        fs::remove_file(path).map_err(|e| format!("{}: {e}", path.display()))?;
        if clean_thumbs {
            if let Some(stem) = path.file_stem() {
                for suffix in [".jpg", ".view.jpg"] {
                    let _ = fs::remove_file(thumbs.join(format!("{}{suffix}", stem.to_string_lossy())));
                }
            }
        }
        if let Some(file) = path.file_name().and_then(|n| n.to_str()) {
            s.names.remove(file);
            s.crops.remove(file);
            if s.last_id.as_deref().and_then(|id| id.strip_prefix("u:")) == Some(file) {
                s.last_id = None;
            }
        }
    }
    if s.options.source == "mine" && library_files(data).is_empty() {
        *ROTATION_ERROR.lock() = None;
        s.options.auto = false;
        s.options.source = "all".into();
    }
    Ok(())
}

#[tauri::command]
pub async fn wallpaper_remove(app: AppHandle, ids: Vec<String>) -> Res<WallState> {
    util::blocking(move || {
        let data = data_of(&app);
        let _g = LOCK.lock();
        let files = removal_files(&data, &ids)?;
        let mut s = load(&data)?;
        if let Some(d) = screens::multiple(&s)? {
            let affected: Vec<_> = d.list.iter().filter(|m| files.iter().any(|p| crop::matches(&data, p, &m.path))).collect();
            if !affected.is_empty() {
                screens::restore_on(&data, &mut s, &d, &affected, false)?;
            }
        } else {
            let current = spi_get()?;
            if files.iter().any(|p| crop::matches(&data, p, &current)) {
                restore(&data, &mut s, false)?;
            }
        }
        let result = remove_copies(&data, &mut s, &files);
        save(&data, &s)?; // Also keep progress if a later file was locked.
        result?;
        sweep(&data, &s);
        build_state(&data, &s)
    }).await
}

/// Put back the last external desktop and stop rotation. A user change made
/// outside StepMaster takes priority, including during removal.
#[tauri::command]
pub async fn wallpaper_restore(app: AppHandle) -> Res<WallState> {
    util::blocking(move || {
        let data = data_of(&app);
        let _g = LOCK.lock();
        let mut s = load(&data)?;
        restore(&data, &mut s, false)?;
        build_state(&data, &s)
    }).await
}

pub fn restore_if_ours(app: &AppHandle, remove_data: bool) -> Res<()> {
    let data = data_of(app);
    let _g = LOCK.lock();
    let mut s = load(&data)?;
    if let Some(d) = screens::multiple(&s)? {
        let ours: Vec<_> = d.list.iter().filter(|m| managed(&data, &s, m)).collect();
        if ours.is_empty() { return Ok(()); }
        return screens::restore_on(&data, &mut s, &d, &ours, remove_data);
    }
    let cur = spi_get()?;
    if !cur.is_empty() && !is_ours(&data, &cur) {
        return Ok(());
    }
    if is_ours(&data, &cur) || owns_solid(&s, &cur) {
        if s.previous.is_none() {
            if !remove_data || !is_ours(&data, &cur) {
                return Ok(());
            }
            // A previous restore may already point at the only surviving copy in kept/.
            s.previous = Some(snapshot()?);
        }
        restore(&data, &mut s, remove_data)?;
    }
    Ok(())
}

fn original_path(p: &Previous) -> Res<String> {
    if p.path.is_empty() || (Path::new(&p.path).is_file() && !p.path.to_ascii_lowercase().contains("transcodedwallpaper")) {
        return Ok(p.path.clone());
    }
    p.backup.clone().filter(|b| Path::new(b).is_file())
        .ok_or_else(|| tr("Прежние обои не найдены", "Previous wallpaper not found"))
}

fn preserve_background(path: &Path, dir: &Path) -> Res<String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let ext = path.extension().and_then(|e| e.to_str()).filter(|e| STORED_EXT.contains(e)).unwrap_or("jpg");
    let dst = dir.join(format!("StepMaster-{}.{ext}", seed()));
    let mut src = fs::File::open(path).map_err(|e| e.to_string())?;
    let mut out = fs::File::create_new(&dst).map_err(|e| e.to_string())?;
    std::io::copy(&mut src, &mut out).map_err(|e| e.to_string())?;
    Ok(dst.to_string_lossy().to_string())
}

fn restore(data: &Path, s: &mut Saved, remove_data: bool) -> Res<()> {
    if let Some(d) = screens::multiple(s)? {
        let chosen = targets(&d.list, &s.options.monitor)?;
        let ours: Vec<_> = chosen.into_iter().filter(|m| managed(data, s, m)).collect();
        return screens::restore_on(data, s, &d, &ours, remove_data);
    }
    let before = snapshot()?;
    if !is_ours(data, &before.path) && !owns_solid(s, &before.path) {
        return Err(tr("Фон уже изменён в Windows", "The background has already changed in Windows"));
    }
    let mut target = s.previous.clone().ok_or_else(|| tr("Нечего возвращать", "Nothing to restore"))?;
    target.path = original_path(&target)?;
    if remove_data && is_ours(data, &target.path) {
        // Windows cannot keep pointing inside the data directory being removed.
        let themes = util::env_path("APPDATA").ok_or_else(|| tr("Нет папки AppData", "Missing AppData"))?.join(r"Microsoft\Windows\Themes");
        target.path = preserve_background(Path::new(&target.path), &themes)?;
    }
    s.last_id = None;
    s.solid = None;
    s.options.auto = false;
    s.previous = None;
    change(data, s, &before, &target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_rules() {
        assert_eq!(pick(0, None, true, 5), 0);
        assert_eq!(pick(1, Some(0), true, 5), 0);
        assert_eq!(pick(4, Some(3), false, 0), 0);
        assert_eq!(pick(4, None, false, 9), 0);
        for seed in 0..50 {
            for c in 0..5 {
                let i = pick(5, Some(c), true, seed);
                assert!(i < 5 && i != c);
            }
        }
    }

    #[test]
    fn ids_are_safe() {
        assert!(valid_file("0123abcd.jpg"));
        assert!(valid_file("a.PNG"));
        for bad in ["", "..\\x.jpg", "a/b.jpg", "C:x.jpg", ".jpg", "x.exe", "x.tmp"] {
            assert!(!valid_file(bad), "{bad}");
        }
        let dir = std::env::temp_dir().join("sm-wall-test");
        assert!(resolve(&dir, "u:..\\..\\secret.jpg").is_err());
        assert!(resolve(&dir, "b:nope").is_err());
        assert!(resolve(&dir, "x:win10").is_err());
        assert!(resolve(&dir, "b:win10").is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_only_selected_library_copies() {
        let dir = std::env::temp_dir().join(format!("sm-bulk-{}", std::process::id()));
        let lib = lib_dir(&dir);
        fs::create_dir_all(&lib).unwrap();
        for name in ["a.jpg", "b.jpg", "c.jpg"] {
            fs::write(lib.join(name), b"copy").unwrap();
        }
        fs::write(dir.join("a.jpg"), b"original").unwrap();
        ensure_builtin(&dir).unwrap();
        let snow = resolve(&dir, "b:snow").unwrap();
        for bad in ["b:snow", "u:../a.jpg", "u:missing.jpg"] {
            assert!(removal_files(&dir, &["u:a.jpg".into(), bad.into()]).is_err());
        }
        let mut s = Saved::default();
        s.options.source = "mine".into();
        s.options.auto = true;
        let files = removal_files(&dir, &["u:a.jpg".into(), "u:a.jpg".into(), "u:c.jpg".into()]).unwrap();
        assert_eq!(files.len(), 2);
        remove_copies(&dir, &mut s, &files).unwrap();
        assert_eq!(library_files(&dir), vec![lib.join("b.jpg")]);
        assert!(s.options.auto);
        remove_copies(&dir, &mut s, &[lib.join("b.jpg")]).unwrap();
        assert!(!s.options.auto);
        assert!(snow.is_file());
        assert_eq!(fs::read(dir.join("a.jpg")).unwrap(), b"original");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn fits_map() {
        assert_eq!(fit_values("fill"), ("10", "0"));
        assert_eq!(fit_values("fit"), ("6", "0"));
        assert_eq!(fit_values("weird"), ("10", "0"));
        assert!(same_path("C:/A/b.jpg", "c:\\a\\B.JPG"));
        assert!(!same_path("", ""));
    }

    #[test]
    fn colors_positions_and_battery() {
        assert_eq!(parse_color("#12ABEF").unwrap(), 0xEFAB12);
        assert_eq!(color_hex(parse_color("#09aabb").unwrap()), "#09AABB");
        for bad in ["#aabb","000000","#-12345","#00zz33"] { assert!(parse_color(bad).is_err()); }
        assert_eq!(fit_values("tile"), ("0","1"));
        assert_eq!(fit_values("span"), ("22","0"));
        let mut s: Saved = serde_json::from_str(r#"{"options":{"auto":true,"interval":1},"lastChange":1}"#).unwrap();
        assert!(!due(&s, 60, false, false));
        assert!(due(&s, 61, false, true));
        s.options.pause_on_battery = true;
        assert!(!due(&s, 61, false, true));
        assert!(due(&s, 61, false, false));
        s.options.interval = 0;
        assert!(!due(&s, 90000, false, false));
        assert!(due(&s, 61, true, false));
        s.options.auto = false;
        assert!(!due(&s, 61, true, false));
    }

    #[test]
    fn folder_import_skips_nested_and_keeps_renames() {
        let data = std::env::temp_dir().join(format!("sm-import-{}", seed()));
        let dir = data.join("albums");
        fs::create_dir_all(dir.join("nested")).unwrap();
        let image = dir.join("test.JPG");
        fs::write(&image, BUILTIN[0].thumb).unwrap();
        fs::write(dir.join("nested/extra.jpg"), BUILTIN[1].thumb).unwrap();
        fs::write(dir.join("other.txt"), b"text").unwrap();
        let files = folder_images(&dir).unwrap();
        assert_eq!(files, vec![image.clone()]);
        let first = add_images(&data, files.clone()).unwrap();
        assert_eq!(first.added, 1);
        let mut s = load(&data).unwrap();
        *s.names.values_mut().next().unwrap() = "My name".into();
        save(&data, &s).unwrap();
        let again = add_images(&data, files).unwrap();
        assert_eq!((again.added, again.duplicates), (0, 1));
        assert_eq!(again.state.mine[0].name, "My name");
        assert!(check_batch(201).is_err());
        assert!(!is_ours(&data, &data.join("wallpapers2/x.jpg").to_string_lossy()));
        let kept = preserve_background(&image, &data.join("Themes")).unwrap();
        let previous = Previous { path: "missing.jpg".into(), backup: Some(kept.clone()), ..Previous::default() };
        assert_eq!(original_path(&previous).unwrap(), kept);
        assert_eq!(fs::read(kept).unwrap(), fs::read(image).unwrap());
        fs::remove_dir_all(&data).unwrap();
    }

    /// Real system: sets a built-in wallpaper, then restores the original. Run with --ignored.
    #[test]
    #[ignore]
    fn live_set_and_restore() {
        let dir = std::env::temp_dir().join("sm-wall-live");
        let mut s = Saved::default();
        let before = spi_get().unwrap();
        apply(&dir, &mut s, "b:cat").unwrap();
        apply(&dir, &mut s, "b:xp").unwrap();
        let st = build_state(&dir, &s).unwrap();
        println!("before={before} now={} current={:?}", spi_get().unwrap(), st.current);
        assert_eq!(st.current.as_deref(), Some("b:xp"));
        std::thread::sleep(Duration::from_secs(2));
        assert!(build_state(&dir, &s).unwrap().can_restore);
        restore(&dir, &mut s, false).unwrap();
        println!("restored={}", spi_get().unwrap());
        assert!(same_path(&spi_get().unwrap(), &before) || before.is_empty());
    }
}
