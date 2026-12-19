//! Game mode: reversible tweaks with saved previous values; per-game GPU preference.
use crate::settings::write_json;
use crate::system::{is_critical, list_processes, ProcessInfo};
use crate::util::{self, tr, Res};
use crate::AppState;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Manager, State};
use winreg::enums::*;
use winreg::{RegKey, HKEY};

const HIGH_PERF: &str = "8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c";
const GAMEBAR: &str = r"Software\Microsoft\GameBar";
const PERSONALIZE: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
const WU_UX: &str = r"SOFTWARE\Microsoft\WindowsUpdate\UX\Settings";
const INET_SETTINGS: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";
const WU_VALUES: &[&str] = &[
    "PauseUpdatesStartTime",
    "PauseUpdatesExpiryTime",
    "PauseQualityUpdatesStartTime",
    "PauseQualityUpdatesEndTime",
    "PauseFeatureUpdatesStartTime",
    "PauseFeatureUpdatesEndTime",
];

#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(rename_all = "camelCase", default)]
struct Saved {
    active: bool,
    since: Option<u64>,
    applied: Vec<String>,
    power_scheme: Option<String>,
    /// Power plan we created by duplicating "High performance" (deleted on revert).
    created_scheme: Option<String>,
    auto_game_mode: Option<PrevDword>,
    transparency: Option<PrevDword>,
    client_anim: Option<bool>,
    wu_values: Option<HashMap<String, String>>,
    /// ProxyEnable before game mode turned the system proxy off.
    proxy_enable: Option<u32>,
    /// Programs closed by game mode, started again (not elevated) when it is turned off.
    relaunch: Vec<String>,
}

impl Saved {
    fn pending_options(&self) -> Vec<String> {
        [
            ("powerPlan", self.power_scheme.is_some() || self.created_scheme.is_some()),
            ("gameMode", self.auto_game_mode.is_some()),
            ("visualEffects", self.transparency.is_some() || self.client_anim.is_some()),
            ("pauseUpdates", self.wu_values.is_some()),
            ("disableProxy", self.proxy_enable.is_some()),
            ("relaunch", !self.relaunch.is_empty()),
        ].into_iter().filter(|(_, pending)| *pending).map(|(name, _)| name.to_string()).collect()
    }
}

/// Previous registry value, explicitly recording "did not exist" (so revert deletes it).
#[derive(Serialize, Deserialize, Default, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "camelCase", default)]
struct PrevDword {
    existed: bool,
    value: u32,
}

impl PrevDword {
    fn of(v: Option<u32>) -> Self {
        Self { existed: v.is_some(), value: v.unwrap_or(0) }
    }
    fn restore(self) -> Option<u32> {
        self.existed.then_some(self.value)
    }
}

fn state_path(dir: &Path) -> PathBuf {
    dir.join("game-mode.json")
}

pub fn is_active(dir: &Path) -> bool {
    load(dir).is_ok_and(|s| s.active)
}

/// Missing means the first run. Never overwrite a snapshot we cannot read or parse.
fn load(dir: &Path) -> Res<Saved> {
    let text = match std::fs::read_to_string(state_path(dir)) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Saved::default()),
        Err(e) => return Err(format!("game-mode.json: {e}")),
    };
    serde_json::from_str(&text).map_err(|e| format!("game-mode.json: {e}"))
}

pub(crate) fn is_laptop() -> bool {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut s: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
    if unsafe { GetSystemPowerStatus(&mut s) } == 0 {
        return false;
    }
    // 128 = no system battery, 255 = unknown.
    s.BatteryFlag != 128 && s.BatteryFlag != 255
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    active: bool,
    since: Option<u64>,
    applied: Vec<String>,
    is_laptop: bool,
    /// File names of the programs that will be opened again when game mode is turned off.
    relaunch: Vec<String>,
    /// The system proxy (often a VPN client) is on right now.
    proxy_on: bool,
}

fn proxy_enabled() -> Res<bool> {
    Ok(get_dword(HKEY_CURRENT_USER, INET_SETTINGS, "ProxyEnable")? == Some(1))
}

fn status_of(s: &Saved) -> Status {
    Status {
        active: s.active,
        since: s.since,
        applied: s.applied.clone(),
        is_laptop: is_laptop(),
        relaunch: s.relaunch.iter().map(|p| Path::new(p).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()).collect(),
        proxy_on: proxy_enabled().unwrap_or(false),
    }
}

#[tauri::command]
pub fn game_status(state: State<'_, AppState>) -> Res<Status> {
    Ok(status_of(&load(&state.data_dir)?))
}

fn active_scheme() -> Option<String> {
    let (ok, out, _) = util::run_hidden("powercfg.exe", &["/getactivescheme"]).ok()?;
    if !ok {
        return None;
    }
    find_guid(&out)
}

/// First GUID-looking token (8-4-4-4-12 hex) in text.
pub fn find_guid(text: &str) -> Option<String> {
    let b = text.as_bytes();
    if b.len() < 36 {
        return None;
    }
    for i in 0..=b.len() - 36 {
        if !text.is_char_boundary(i) || !text.is_char_boundary(i + 36) {
            continue;
        }
        let cand = &text[i..i + 36];
        let ok = cand.char_indices().all(|(j, c)| if [8, 13, 18, 23].contains(&j) { c == '-' } else { c.is_ascii_hexdigit() });
        if ok {
            return Some(cand.to_lowercase());
        }
    }
    None
}

fn set_scheme(guid: &str) -> bool {
    util::run_hidden("powercfg.exe", &["/setactive", guid]).map(|r| r.0).unwrap_or(false)
}

fn delete_scheme(guid: &str) -> Res<()> {
    if guid.len() != 36 || find_guid(guid).is_none() {
        return Err(tr("Неверный код плана питания", "Invalid power plan ID"));
    }
    let (ok, _, _) = util::run_hidden("powercfg.exe", &["/delete", guid])?;
    if !ok {
        // A retry after a failed snapshot write may find that the plan is already gone.
        let (listed, out, _) = util::run_hidden("powercfg.exe", &["/list"])?;
        if !listed || !out.lines().any(|line| find_guid(line).is_some()) || out.to_lowercase().contains(&guid.to_lowercase()) {
            return Err(tr("Не удалось удалить временный план питания", "Couldn't delete the temporary power plan"));
        }
    }
    Ok(())
}

/// Save the copy's GUID before switching to it. An interrupted switch must be reversible.
fn enable_high_performance(saved: &mut Saved, persist: impl FnOnce(&Saved) -> Res<()>) -> Res<()> {
    if set_scheme(HIGH_PERF) {
        return Ok(());
    }
    // Hidden on many laptops (Modern Standby): create a copy, then activate it.
    let (ok, out, _) = util::run_hidden("powercfg.exe", &["-duplicatescheme", HIGH_PERF])?;
    let unavailable = || tr("План «Высокая производительность» недоступен на этом ПК", "High performance plan isn't available on this PC");
    if !ok {
        return Err(unavailable());
    }
    let guid = find_guid(&out.to_lowercase().replace(HIGH_PERF, "")).ok_or_else(unavailable)?;
    saved.created_scheme = Some(guid.clone());
    let result = persist(saved).and_then(|_| set_scheme(&guid).then_some(()).ok_or_else(unavailable));
    if let Err(e) = result {
        let mut errors = vec![e];
        restore_pending(&mut saved.created_scheme, &mut errors, |g| delete_scheme(g));
        return Err(errors.join("; "));
    }
    Ok(())
}

/// Only "not found" means there was no value. Access and type errors must stop the change.
fn optional<T>(result: io::Result<T>) -> Res<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

fn get_dword(hive: HKEY, path: &str, name: &str) -> Res<Option<u32>> {
    optional(RegKey::predef(hive).open_subkey(path).and_then(|k| k.get_value(name)))
}

fn set_dword(hive: HKEY, path: &str, name: &str, v: Option<u32>) -> Res<()> {
    match v {
        Some(v) => RegKey::predef(hive).create_subkey(path)
            .and_then(|(k, _)| k.set_value(name, &v)).map_err(|e| e.to_string()),
        None => optional(RegKey::predef(hive).open_subkey_with_flags(path, KEY_SET_VALUE)
            .and_then(|k| k.delete_value(name))).map(|_| ()),
    }
}

fn set_transparency(value: Option<u32>) -> Res<()> {
    set_dword(HKEY_CURRENT_USER, PERSONALIZE, "EnableTransparency", value)
        .map_err(|e| format!("{}: {e}", tr("Прозрачность", "Transparency")))
}

fn client_animation() -> Res<bool> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION};
    let mut v: i32 = 0;
    let ok = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, &mut v as *mut _ as *mut _, 0) };
    if ok == 0 {
        return Err(format!("SPI_GETCLIENTAREAANIMATION: {}", io::Error::last_os_error()));
    }
    Ok(v != 0)
}

fn set_client_animation(on: bool) -> Res<()> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE, SPI_SETCLIENTAREAANIMATION,
    };
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_SETCLIENTAREAANIMATION,
            0,
            on as usize as *mut _,
            SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
        )
    };
    if ok == 0 {
        return Err(format!("SPI_SETCLIENTAREAANIMATION: {}", io::Error::last_os_error()));
    }
    Ok(())
}

/// Clear only a successfully restored value. Other settings can still be restored on error.
fn restore_pending<T>(previous: &mut Option<T>, errors: &mut Vec<String>, restore: impl FnOnce(&T) -> Res<()>) {
    if let Some(value) = previous.as_ref() {
        match restore(value) {
            Ok(()) => *previous = None,
            Err(e) => errors.push(e),
        }
    }
}

fn apply_visuals(
    saved: &mut Saved,
    mut transparency: impl FnMut(Option<u32>) -> Res<()>,
    animation: impl FnOnce(bool) -> Res<()>,
) -> Res<()> {
    if let Err(e) = transparency(Some(0)) {
        saved.transparency = None;
        saved.client_anim = None;
        return Err(e);
    }
    if let Err(e) = animation(false) {
        saved.client_anim = None;
        let mut errors = vec![e];
        restore_pending(&mut saved.transparency, &mut errors, |prev| transparency(prev.restore()));
        return Err(errors.join("; "));
    }
    saved.applied.push("visualEffects".into());
    Ok(())
}

fn iso(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    let date = crate::programs::civil_from_days(days);
    format!("{date}T{:02}:{:02}:{:02}Z", rem / 3600, (rem % 3600) / 60, rem % 60)
}

fn read_wu() -> Res<HashMap<String, String>> {
    let mut m = HashMap::new();
    if let Some(k) = optional(RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(WU_UX, KEY_READ | KEY_WOW64_64KEY))? {
        for n in WU_VALUES {
            if let Some(v) = optional(k.get_value::<String, _>(n))? {
                if !valid_pause_value(&v) {
                    return Err(tr("Не удалось сохранить текущую паузу обновлений", "Couldn't back up the current update pause"));
                }
                m.insert((*n).to_string(), v);
            }
        }
    }
    Ok(m)
}

/// Only well-formed pause dates no further than 40 days ahead are ever written
/// (game-mode.json lives in a user-writable folder, so its values are not trusted).
fn valid_pause_value(v: &str) -> bool {
    let b = v.as_bytes();
    let shape = b.len() == 20
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            10 => *c == b'T',
            13 | 16 => *c == b':',
            19 => *c == b'Z',
            _ => c.is_ascii_digit(),
        });
    if !shape {
        return false;
    }
    let limit = iso(SystemTime::now() + std::time::Duration::from_secs(40 * 86400));
    v <= limit.as_str()
}

fn write_wu(values: &HashMap<String, String>) -> Res<()> {
    if values.values().any(|v| !valid_pause_value(v)) {
        return Err(tr("Неверная дата паузы обновлений", "Invalid update pause date"));
    }
    let (k, _) = RegKey::predef(HKEY_LOCAL_MACHINE)
        .create_subkey_with_flags(WU_UX, KEY_READ | KEY_WRITE | KEY_WOW64_64KEY)
        .map_err(|e| e.to_string())?;
    for n in WU_VALUES {
        match values.get(*n) {
            Some(v) => k.set_value(n, v).map_err(|e| e.to_string())?,
            None => {
                optional(k.delete_value(n))?;
            }
        }
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Options {
    power_plan: bool,
    game_mode: bool,
    visual_effects: bool,
    pause_updates: bool,
    close_apps: Vec<String>,
    /// Turn off the system proxy (VPN clients set one; it can break game downloads).
    #[serde(default)]
    disable_proxy: bool,
    /// Open the closed programs again when game mode is turned off.
    #[serde(default)]
    relaunch: bool,
}

/// Capture every requested value before we touch the system. A failed read skips that
/// option entirely, otherwise a later undo would have to guess what to restore.
fn snapshot(options: &Options, errors: &mut Vec<String>) -> Saved {
    let mut saved = Saved {
        active: true,
        since: Some(SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)),
        ..Saved::default()
    };
    if options.power_plan {
        saved.power_scheme = active_scheme();
        if saved.power_scheme.is_none() {
            errors.push(tr("Не удалось прочитать план питания", "Couldn't read the current power plan"));
        }
    }
    if options.game_mode {
        match get_dword(HKEY_CURRENT_USER, GAMEBAR, "AutoGameModeEnabled") {
            Ok(v) => saved.auto_game_mode = Some(PrevDword::of(v)),
            Err(e) => errors.push(format!("AutoGameModeEnabled: {e}")),
        }
    }
    if options.visual_effects {
        let transparency = get_dword(HKEY_CURRENT_USER, PERSONALIZE, "EnableTransparency");
        match (transparency, client_animation()) {
            (Ok(t), Ok(a)) => {
                saved.transparency = Some(PrevDword::of(t));
                saved.client_anim = Some(a);
            }
            (Err(e), _) => errors.push(format!("EnableTransparency: {e}")),
            (_, Err(e)) => errors.push(e),
        }
    }
    if options.pause_updates {
        match read_wu() {
            Ok(values) => saved.wu_values = Some(values),
            Err(e) => errors.push(e),
        }
    }
    if options.disable_proxy {
        match proxy_enabled() {
            Ok(true) => saved.proxy_enable = Some(1),
            Ok(false) => {}
            Err(e) => errors.push(format!("ProxyEnable: {e}")),
        }
    }
    saved
}

/// A path from game-mode.json (user-writable folder) that is safe to start again:
/// a local, existing .exe. It is started through Explorer, so never with our admin rights.
fn relaunchable(p: &str) -> bool {
    let path = Path::new(p);
    !p.starts_with(r"\\")
        && path.is_absolute()
        && path.extension().map(|e| e.eq_ignore_ascii_case("exe")).unwrap_or(false)
        && path.is_file()
        && !util::is_protected_path(path)
}

/// Starts the programs game mode closed. Explorer starts them as the normal user (not elevated);
/// programs that are already running again are skipped.
fn relaunch_apps(paths: &[String]) {
    use std::os::windows::process::CommandExt;
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};
    let mut sys = System::new();
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing().with_exe(sysinfo::UpdateKind::Always));
    let running: Vec<String> = sys.processes().values().filter_map(|p| p.exe().map(|e| e.to_string_lossy().to_lowercase())).collect();
    for p in paths.iter().take(30) {
        if !relaunchable(p) || running.contains(&p.to_lowercase()) {
            continue;
        }
        let _ = std::process::Command::new(util::sys_tool("explorer.exe")).raw_arg(format!("\"{}\"", p.replace('"', ""))).spawn();
    }
}

#[tauri::command]
pub async fn game_apply(app: AppHandle, options: Options) -> Res<Status> {
    if !util::is_admin() {
        return Err(util::need_admin());
    }
    util::blocking(move || {
        let _g = GAME_LOCK.lock();
        let st = app.state::<AppState>();
        let dir = st.data_dir.clone();
        let saved = load(&dir)?;
        if saved.active {
            return Ok(status_of(&saved));
        }
        let path = state_path(&dir);
        let mut errors = Vec::new();
        let mut saved = snapshot(&options, &mut errors);
        let persist = |s: &Saved| write_json(&path, s);
        persist(&saved)?;

        if saved.power_scheme.is_some() {
            match enable_high_performance(&mut saved, persist) {
                Ok(()) => saved.applied.push("powerPlan".into()),
                Err(e) => {
                    saved.power_scheme = None;
                    errors.push(e);
                }
            }
        }
        if saved.auto_game_mode.is_some() {
            match set_dword(HKEY_CURRENT_USER, GAMEBAR, "AutoGameModeEnabled", Some(1)) {
                Ok(()) => saved.applied.push("gameMode".into()),
                Err(e) => {
                    saved.auto_game_mode = None;
                    errors.push(e);
                }
            }
        }
        if saved.transparency.is_some() && saved.client_anim.is_some() {
            if let Err(e) = apply_visuals(&mut saved, set_transparency, set_client_animation) {
                errors.push(e);
            }
        }
        if saved.wu_values.is_some() {
            let now = SystemTime::now();
            let until = now + std::time::Duration::from_secs(24 * 3600);
            let mut v = HashMap::new();
            for (a, b) in [
                ("PauseUpdatesStartTime", now),
                ("PauseUpdatesExpiryTime", until),
                ("PauseQualityUpdatesStartTime", now),
                ("PauseQualityUpdatesEndTime", until),
                ("PauseFeatureUpdatesStartTime", now),
                ("PauseFeatureUpdatesEndTime", until),
            ] {
                v.insert(a.to_string(), iso(b));
            }
            match write_wu(&v) {
                Ok(()) => saved.applied.push("pauseUpdates".into()),
                Err(e) => {
                    errors.push(e);
                    // Some of the six values may have been changed already.
                    restore_pending(&mut saved.wu_values, &mut errors, write_wu);
                }
            }
        }
        if saved.proxy_enable.is_some() {
            match crate::diagnostics::set_proxy_enable(0) {
                Ok(()) => saved.applied.push("disableProxy".into()),
                Err(e) => {
                    saved.proxy_enable = None;
                    errors.push(e);
                }
            }
        }
        if !options.close_apps.is_empty() {
            let wanted: Vec<String> = options.close_apps.iter().map(|n| n.to_lowercase()).collect();
            let victims: Vec<ProcessInfo> = list_processes(&st).into_iter().filter(|p| wanted.contains(&p.name.to_lowercase()) && !is_critical(&p.name.to_lowercase())).collect();
            if options.relaunch {
                // One start per program (a browser has dozens of processes with the same exe).
                for p in &victims {
                    if let Some(exe) = &p.exe {
                        if relaunchable(exe) && !saved.relaunch.iter().any(|x| x.eq_ignore_ascii_case(exe)) {
                            saved.relaunch.push(exe.clone());
                        }
                    }
                }
                if !saved.relaunch.is_empty() {
                    saved.applied.push("relaunch".into());
                }
                persist(&saved)?;
            }
            for p in victims {
                let _ = crate::system::kill_pid(&st, p.pid);
            }
        }
        if !errors.is_empty() && saved.pending_options().is_empty() {
            persist(&Saved::default())?;
            return Err(errors.join("; "));
        }
        persist(&saved)?;
        if let Err(e) = crate::journal::try_add_at(&dir, "game_mode", "", "", Some(crate::journal::Undo::GameMode)) {
            errors.push(e);
        }
        if !errors.is_empty() {
            let message = tr("Игровой режим применён частично", "Game mode was only partially applied");
            return Err(format!("{message}: {}", errors.join("; ")));
        }
        Ok(status_of(&saved))
    })
    .await
}

#[tauri::command]
pub async fn game_revert(app: AppHandle) -> Res<Status> {
    let dir = app.state::<AppState>().data_dir.clone();
    util::blocking(move || revert_at(&dir)).await
}

/// Puts back everything game mode changed (also used by uninstall).
/// Turn on / turn off one at a time: a double click must not save already-changed values as "previous".
static GAME_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

pub fn revert_at(dir: &std::path::Path) -> Res<Status> {
    revert_inner(dir, true)
}

/// Uninstall: put settings back, but don't open the closed programs again.
pub fn revert_quiet(dir: &std::path::Path) -> Res<Status> {
    revert_inner(dir, false)
}

fn revert_inner(dir: &std::path::Path, relaunch: bool) -> Res<Status> {
    let _g = GAME_LOCK.lock();
    {
        let dir = dir.to_path_buf();
        let saved = load(&dir)?;
        if !saved.active {
            return Ok(status_of(&saved));
        }
        if !util::is_admin() {
            return Err(util::need_admin());
        }
        let mut errors = Vec::new();
        // What is still not restored; written back on failure so "Revert" can be retried.
        let mut left = saved.clone();
        // Restore whatever was saved, even if the step didn't finish (crash mid-apply).
        if let Some(g) = &saved.power_scheme {
            if find_guid(g).is_some() && !set_scheme(g) {
                errors.push(tr("Не удалось вернуть план питания", "Couldn't restore the power plan"));
            } else {
                left.power_scheme = None;
            }
        }
        if let Some(created) = &saved.created_scheme {
            // Never delete the plan we may still be running on.
            if left.power_scheme.is_none() {
                if find_guid(created).is_some() && saved.power_scheme.as_deref() != Some(created.as_str()) {
                    let _ = util::run_hidden("powercfg.exe", &["/delete", created]);
                }
                left.created_scheme = None;
            }
        }
        if let Some(prev) = saved.auto_game_mode {
            match set_dword(HKEY_CURRENT_USER, GAMEBAR, "AutoGameModeEnabled", prev.restore()) {
                Ok(()) => left.auto_game_mode = None,
                Err(e) => errors.push(e),
            }
        }
        restore_pending(&mut left.transparency, &mut errors, |prev| {
            set_dword(HKEY_CURRENT_USER, PERSONALIZE, "EnableTransparency", prev.restore())
        });
        restore_pending(&mut left.client_anim, &mut errors, |prev| set_client_animation(*prev));
        if let Some(prev) = &saved.wu_values {
            match write_wu(prev) {
                Ok(()) => left.wu_values = None,
                Err(e) => errors.push(e),
            }
        }
        if let Some(prev) = saved.proxy_enable {
            // Only 0/1 are meaningful; anything else in the (untrusted) file means "was on".
            match crate::diagnostics::set_proxy_enable(if prev == 0 { 0 } else { 1 }) {
                Ok(()) => left.proxy_enable = None,
                Err(e) => errors.push(e),
            }
        }
        if !saved.relaunch.is_empty() {
            if relaunch {
                relaunch_apps(&saved.relaunch);
            }
            left.relaunch.clear();
        }
        if !errors.is_empty() {
            left.applied = left.pending_options();
            write_json(&state_path(&dir), &left)?;
            return Err(errors.join("; "));
        }
        let cleared = Saved::default();
        write_json(&state_path(&dir), &cleared)?;
        crate::journal::mark_reverted(&dir, |u| matches!(u, crate::journal::Undo::GameMode))?;
        Ok(status_of(&cleared))
    }
}

/// Known heavy background apps + anything above 500 MB that isn't a system process.
const HEAVY: &[&str] = &[
    "chrome.exe", "msedge.exe", "firefox.exe", "opera.exe", "browser.exe", "brave.exe", "vivaldi.exe",
    "discord.exe", "telegram.exe", "teams.exe", "ms-teams.exe", "onedrive.exe", "spotify.exe", "slack.exe",
    "skype.exe", "zoom.exe", "viber.exe", "whatsapp.exe", "qbittorrent.exe", "utorrent.exe", "creative cloud.exe",
    "adobecollabsync.exe", "dropbox.exe", "yandexdisk2.exe", "googledrivefs.exe",
    // Live wallpapers and desktop widgets: little memory, but they keep the GPU/CPU busy.
    "wallpaper32.exe", "wallpaper64.exe", "rainmeter.exe", "lively.exe",
];

#[tauri::command]
pub async fn game_candidates(app: AppHandle) -> Res<Vec<ProcessInfo>> {
    util::blocking(move || Ok(candidates(&app.state::<AppState>()))).await
}

fn candidates(state: &AppState) -> Vec<ProcessInfo> {
    let mut by_name: HashMap<String, ProcessInfo> = HashMap::new();
    for p in list_processes(state) {
        let n = p.name.to_lowercase();
        if is_critical(&n) || n == "explorer.exe" || n.starts_with("stepmaster") {
            continue;
        }
        by_name
            .entry(n)
            .and_modify(|e| {
                e.memory += p.memory;
                e.cpu += p.cpu;
            })
            .or_insert(p);
    }
    let mut out: Vec<ProcessInfo> = by_name
        .into_iter()
        .filter(|(n, p)| {
            HEAVY.contains(&n.as_str())
                || (p.memory > 500 * 1024 * 1024
                    && p.exe.as_deref().map(|e| !e.to_lowercase().contains(r"\windows\")).unwrap_or(false))
        })
        .map(|(_, p)| p)
        .collect();
    out.sort_by_key(|x| std::cmp::Reverse(x.memory));
    out
}

const GPU_KEY: &str = r"Software\Microsoft\DirectX\UserGpuPreferences";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuPref {
    exe: String,
    pref: u32,
}

#[tauri::command]
pub fn gpu_prefs() -> Vec<GpuPref> {
    let Ok(k) = RegKey::predef(HKEY_CURRENT_USER).open_subkey(GPU_KEY) else { return vec![] };
    let mut out: Vec<GpuPref> = k
        .enum_values()
        .flatten()
        .filter_map(|(name, _)| {
            let data: String = k.get_value(&name).ok()?;
            let pref = data
                .split(';')
                .find_map(|kv| kv.strip_prefix("GpuPreference="))
                .and_then(|v| v.trim().parse::<u32>().ok())?;
            name.to_lowercase().ends_with(".exe").then_some(GpuPref { exe: name, pref })
        })
        .collect();
    out.sort_by_key(|g| g.exe.to_lowercase());
    out
}

#[tauri::command]
pub fn gpu_pref_set(app: AppHandle, exe: String, pref: u32) -> Res<()> {
    let p = Path::new(&exe);
    if !p.is_absolute() || !exe.to_lowercase().ends_with(".exe") || !p.is_file() || pref > 2 {
        return Err(tr("Выберите .exe файл игры", "Choose the game's .exe file"));
    }
    let (k, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(GPU_KEY).map_err(|e| e.to_string())?;
    let old = k.get_value::<String, _>(&exe).ok();
    let v = merge_gpu(old.as_deref(), Some(pref)).unwrap_or_default();
    k.set_value(&exe, &v).map_err(|e| e.to_string())?;
    crate::journal::add(&app, "gpu_pref", &exe, &pref.to_string(), Some(crate::journal::Undo::GpuPref { exe: exe.clone(), value: old }));
    Ok(())
}

/// Journal undo: puts the exact previous registry value back (or removes it if there was none).
pub fn gpu_pref_restore(exe: &str, value: Option<&str>) -> Res<()> {
    let (k, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(GPU_KEY).map_err(|e| e.to_string())?;
    match value {
        Some(v) => k.set_value(exe, &v.to_string()).map_err(|e| e.to_string()),
        None => match k.delete_value(exe) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        },
    }
}

/// The same registry value also holds other Windows graphics settings for this exe
/// (VRR, windowed-game optimisations, Auto HDR): change only the GpuPreference token.
fn merge_gpu(old: Option<&str>, pref: Option<u32>) -> Option<String> {
    let mut parts: Vec<String> = old
        .unwrap_or("")
        .split(';')
        .map(str::trim)
        .filter(|t| !t.is_empty() && !t.to_ascii_lowercase().starts_with("gpupreference="))
        .map(String::from)
        .collect();
    if let Some(p) = pref {
        parts.insert(0, format!("GpuPreference={p}"));
    }
    (!parts.is_empty()).then(|| parts.iter().map(|t| format!("{t};")).collect())
}

#[tauri::command]
pub fn gpu_pref_remove(app: AppHandle, exe: String) -> Res<()> {
    let k = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(GPU_KEY, KEY_READ | KEY_WRITE)
        .map_err(|e| e.to_string())?;
    let old = k.get_value::<String, _>(&exe).ok();
    match merge_gpu(old.as_deref(), None) {
        Some(rest) => k.set_value(&exe, &rest).map_err(|e| e.to_string())?,
        None => k.delete_value(&exe).map_err(|e| e.to_string())?,
    }
    crate::journal::add(&app, "gpu_pref_remove", &exe, "", Some(crate::journal::Undo::GpuPref { exe: exe.clone(), value: old }));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn visual_failures_keep_only_unrestored_values() {
        let mut state = Saved { transparency: Some(PrevDword::of(Some(1))), client_anim: Some(true), ..Saved::default() };
        assert!(apply_visuals(&mut state, |v| if v == Some(0) { Ok(()) } else { Err("write".into()) }, |_| Err("animation".into())).is_err());
        assert!(state.transparency.is_some() && state.client_anim.is_none());
        let mut errors = Vec::new();
        restore_pending(&mut state.transparency, &mut errors, |_| Err("busy".into()));
        assert!(state.transparency.is_some() && errors.len() == 1);
        restore_pending(&mut state.transparency, &mut errors, |_| Ok(()));
        assert!(state.transparency.is_none());
    }

    #[test]
    fn gpu_tokens_kept() {
        assert_eq!(merge_gpu(None, Some(2)).as_deref(), Some("GpuPreference=2;"));
        assert_eq!(merge_gpu(Some("SwapEffectUpgradeEnable=1;GpuPreference=1;"), Some(2)).as_deref(), Some("GpuPreference=2;SwapEffectUpgradeEnable=1;"));
        assert_eq!(merge_gpu(Some("GpuPreference=1;VRROptimizeEnable=0;"), None).as_deref(), Some("VRROptimizeEnable=0;"));
        assert_eq!(merge_gpu(Some("GpuPreference=1;"), None), None);
    }
    #[test]
    fn guid() {
        assert_eq!(
            find_guid("Power Scheme GUID: 381b4222-f694-41f0-9685-ff5bb260df2e  (Balanced)").as_deref(),
            Some("381b4222-f694-41f0-9685-ff5bb260df2e")
        );
        assert_eq!(find_guid("nothing here"), None);
        assert_eq!(find_guid("Схема питания: 8C5E7FDA-E8BF-4A96-9A85-A6E23A8C635C").as_deref(), Some(HIGH_PERF));
    }
    #[test]
    fn iso_format() {
        assert_eq!(iso(UNIX_EPOCH), "1970-01-01T00:00:00Z");
    }
    #[test]
    fn prev_value_round_trip_keeps_missing() {
        let s = Saved { auto_game_mode: Some(PrevDword::of(None)), transparency: Some(PrevDword::of(Some(1))), ..Saved::default() };
        let back: Saved = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.auto_game_mode.unwrap().restore(), None); // was absent -> delete on revert
        assert_eq!(back.transparency.unwrap().restore(), Some(1));
    }

    #[test]
    fn pause_values_validated() {
        let soon = iso(SystemTime::now() + std::time::Duration::from_secs(86400));
        assert!(valid_pause_value(&soon));
        assert!(!valid_pause_value("2099-01-01T00:00:00Z"));
        assert!(!valid_pause_value("garbage"));
        assert!(!valid_pause_value("2026-11-16T17:00:00"));
    }
}
