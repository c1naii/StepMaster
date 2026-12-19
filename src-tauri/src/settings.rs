//! App settings (JSON in the data folder), autostart via Task Scheduler, global hotkey.
use crate::util::{self, tr, Res};
use crate::AppState;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub language: String,
    pub autostart: bool,
    pub start_minimized: bool,
    pub close_to_tray: bool,
    pub motion: String,
    pub hotkey: String,
    pub tray_monitor: bool,
    /// Show the update popup (bottom-right) even when the window isn't open.
    pub update_notify: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: "ru".into(),
            autostart: false,
            start_minimized: false,
            close_to_tray: true,
            motion: "full".into(),
            hotkey: "Ctrl+Shift+Space".into(),
            tray_monitor: true,
            update_notify: true,
        }
    }
}

impl Settings {
    fn sanitized(mut self) -> Self {
        if !crate::util::LANGS.contains(&self.language.as_str()) {
            self.language = "ru".into();
        }
        if !["full", "reduced", "off"].contains(&self.motion.as_str()) {
            self.motion = "full".into();
        }
        if self.hotkey.len() > 40 {
            self.hotkey = String::new();
        }
        self
    }
}

fn settings_path(dir: &Path) -> PathBuf {
    dir.join("settings.json")
}

pub fn load(dir: &Path) -> Settings {
    std::fs::read_to_string(settings_path(dir))
        .ok()
        .and_then(|s| serde_json::from_str::<Settings>(&s).ok())
        .unwrap_or_default()
        .sanitized()
}

/// Writers use separate, exclusively created files beside the destination. Never truncate
/// an existing temp file or remove the current JSON if flushing or replacing it fails.
pub fn write_json<T: Serialize>(path: &Path, value: &T) -> Res<()> {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    for _ in 0..32 {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("{}.{id}.tmp", std::process::id()));
        let mut file = match fs::OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        };
        let written = file.write_all(&bytes).and_then(|_| file.sync_all());
        drop(file);
        if let Err(e) = written.and_then(|_| fs::rename(&tmp, path)) {
            let _ = fs::remove_file(tmp);
            return Err(e.to_string());
        }
        return Ok(());
    }
    Err(tr("Не удалось создать временный файл", "Couldn't create a temporary file"))
}

const TASK_NAME: &str = "StepMaster";

/// Registers (or removes) a logon task that starts the app elevated without a UAC prompt.
/// Task Scheduler is used instead of the Run key because the app requires admin rights.
pub fn apply_autostart(enabled: bool) -> Res<()> {
    if enabled {
        register_logon_task(TASK_NAME, "StepMaster autostart", "--autostart", "PT10S", "PT0S")
    } else {
        delete_task(TASK_NAME)
    }
}

/// Removes a scheduled task if it exists.
pub fn delete_task(name: &str) -> Res<()> {
    // schtasks /Query uses the same exit code for a missing task and a failed query.
    util::ps(&format!(
        r"Get-ScheduledTask -TaskPath '\' | Where-Object {{ $_.TaskName -eq {} }} | Unregister-ScheduledTask -Confirm:$false",
        util::psq(name)
    ))
    .map(|_| ())
}

/// Registers a task that starts this exe elevated at the current user's logon, without a UAC
/// prompt. `delay` / `limit` are ISO 8601 durations ("PT10S"; "PT0S" = no time limit).
pub fn register_logon_task(name: &str, description: &str, args: &str, delay: &str, limit: &str) -> Res<()> {
    if !util::is_admin() {
        return Err(util::need_admin());
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let user = format!(
        "{}\\{}",
        std::env::var("USERDOMAIN").unwrap_or_default(),
        std::env::var("USERNAME").unwrap_or_default()
    );
    let xml_escape = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>{description}</Description></RegistrationInfo>
  <Triggers>
    <LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId><Delay>{delay}</Delay></LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel></Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings><StopOnIdleEnd>false</StopOnIdleEnd><RestartOnIdle>false</RestartOnIdle></IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <ExecutionTimeLimit>{limit}</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec><Command>{exe}</Command><Arguments>{args}</Arguments></Exec>
  </Actions>
</Task>"#,
        description = xml_escape(description),
        user = xml_escape(&user),
        delay = xml_escape(delay),
        limit = xml_escape(limit),
        exe = xml_escape(&exe.to_string_lossy()),
        args = xml_escape(args),
    );
    // Registered straight from memory: no temp file another process could swap.
    util::ps(&format!(
        "Register-ScheduledTask -TaskName {} -Xml {} -Force | Out-Null",
        util::psq(name),
        util::psq(&xml)
    ))
    .map(|_| ())
}

/// Registers the initial hotkey. Empty string = off.
pub fn apply_hotkey(app: &AppHandle, hotkey: &str) -> Res<()> {
    replace_hotkey(app, "", hotkey)
}

fn replace_hotkey(app: &AppHandle, old: &str, new: &str) -> Res<()> {
    let gs = app.global_shortcut();
    let previous = old.parse::<Shortcut>().ok().filter(|s| gs.is_registered(*s));
    let next = if new.trim().is_empty() {
        None
    } else {
        Some(new.parse::<Shortcut>().map_err(|_| tr("Неверная горячая клавиша", "Invalid hotkey"))?)
    };
    // A malformed or occupied shortcut must never detach the working one.
    if previous == next {
        return Ok(());
    }
    if let Some(sc) = next {
        gs.register(sc).map_err(|e| {
            tr("Сочетание занято другой программой", "This shortcut is used by another app") + &format!(" ({e})")
        })?;
    }
    if let Some(sc) = previous {
        if let Err(e) = gs.unregister(sc) {
            let mut error = e.to_string();
            if let Some(added) = next {
                if let Err(rollback) = gs.unregister(added) {
                    append_rollback_error(&mut error, rollback);
                }
            }
            return Err(error);
        }
    }
    Ok(())
}

fn append_rollback_error(error: &mut String, cause: impl std::fmt::Display) {
    let message = tr("Не удалось вернуть прежние настройки", "Couldn't restore previous settings");
    error.push_str(&format!("\n{message}: {cause}"));
}

// The startup repair and an interactive save must use the same snapshot and lock.
// Never hold AppState.settings while calling a system utility or the Tauri main thread.
static SAVE_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

pub fn refresh_tasks(app: &AppHandle) {
    if !util::is_admin() {
        return;
    }
    let _guard = SAVE_LOCK.lock();
    let settings = app.state::<AppState>().settings.read().clone();
    if settings.autostart {
        let _ = apply_autostart(true);
    }
    let _ = crate::notify::apply_task(settings.update_notify);
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Change {
    Hotkey,
    Autostart,
    Notifications,
}

fn save_changes(
    old: &Settings,
    new: &Settings,
    mut apply: impl FnMut(Change, &Settings, &Settings) -> Res<()>,
    persist: impl FnOnce() -> Res<()>,
) -> Res<()> {
    let mut applied = Vec::new();
    let result = (|| {
        for (changed, action) in [
            (old.hotkey != new.hotkey, Change::Hotkey),
            (old.autostart != new.autostart, Change::Autostart),
            (old.update_notify != new.update_notify, Change::Notifications),
        ] {
            if changed {
                apply(action, old, new)?;
                applied.push(action);
            }
        }
        persist()
    })();
    result.map_err(|mut error| {
        for action in applied.into_iter().rev() {
            if let Err(e) = apply(action, new, old) {
                append_rollback_error(&mut error, e);
            }
        }
        error
    })
}

#[tauri::command]
pub fn settings_get(state: State<'_, AppState>) -> Settings {
    state.settings.read().clone()
}

#[tauri::command]
pub async fn settings_set(app: AppHandle, settings: Settings) -> Res<Settings> {
    util::blocking(move || {
        let _guard = SAVE_LOCK.lock();
        let state = app.state::<AppState>();
        let new = settings.sanitized();
        let old = state.settings.read().clone();
        save_changes(
            &old,
            &new,
            |action, from, to| match action {
                Change::Hotkey => replace_hotkey(&app, &from.hotkey, &to.hotkey),
                Change::Autostart => apply_autostart(to.autostart),
                Change::Notifications => crate::notify::apply_task(to.update_notify),
            },
            || write_json(&settings_path(&state.data_dir), &new),
        )?;
        *state.settings.write() = new.clone();
        if new.language != old.language {
            *util::LANG.write() = new.language.clone();
            crate::tray::refresh_menu(&app);
        }
        let _ = app.emit("settings://changed", &new);
        Ok(new)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::Change::*;
    use super::*;

    fn changed() -> Settings {
        Settings {
            language: "en".into(),
            autostart: true,
            hotkey: "Ctrl+Alt+S".into(),
            update_notify: false,
            ..Settings::default()
        }
    }

    #[test]
    fn failed_notification_restores_autostart_and_hotkey() {
        let old = Settings::default();
        let mut calls = Vec::new();
        let error = save_changes(
            &old,
            &changed(),
            |action, _, to| {
                calls.push((action, to == &old));
                if action == Notifications {
                    return Err("notification failed".into());
                }
                Ok(())
            },
            || panic!("must not persist a failed change"),
        ).unwrap_err();
        assert_eq!(error, "notification failed");
        assert_eq!(calls, [(Hotkey, false), (Autostart, false), (Notifications, false), (Autostart, true), (Hotkey, true)]);
    }

    #[test]
    fn failed_write_compensates_every_change_even_if_one_undo_fails() {
        let old = Settings::default();
        let mut reverted = Vec::new();
        let error = save_changes(
            &old,
            &changed(),
            |action, from, to| {
                if to == &old {
                    assert_eq!(from, &changed());
                    reverted.push(action);
                    if action == Autostart {
                        return Err("scheduler offline".into());
                    }
                }
                Ok(())
            },
            || Err("disk full".into()),
        ).unwrap_err();
        assert!(error.contains("disk full") && error.contains("scheduler offline"));
        assert_eq!(reverted, [Notifications, Autostart, Hotkey]);
    }

    #[test]
    fn legacy_settings_use_defaults_and_language_only_never_touches_windows() {
        let old: Settings = serde_json::from_str(r#"{"closeToTray":false}"#).unwrap();
        assert!(!old.close_to_tray && old.update_notify);
        let new = Settings { language: "de".into(), ..old.clone() };
        let mut persisted = false;
        save_changes(&old, &new, |_, _, _| panic!("unrelated change"), || {
            persisted = true;
            Ok(())
        }).unwrap();
        assert!(persisted);
        let json = serde_json::to_value(&new).unwrap();
        assert_eq!(json["updateNotify"], true);
        assert_eq!(json["closeToTray"], false);
    }

    fn test_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("StepMaster-settings-{}-{:?}", std::process::id(), std::thread::current().id()));
        fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn failed_replace_keeps_old_file_and_cleans_up_own_temp() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = test_dir();
        let path = settings_path(&dir);
        let unrelated = path.with_extension("tmp");
        fs::write(&unrelated, b"keep").unwrap();
        write_json(&path, &Settings::default()).unwrap();
        let locked = fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
        assert!(write_json(&path, &changed()).is_err());
        drop(locked);
        assert_eq!(load(&dir), Settings::default());
        assert_eq!(fs::read(&unrelated).unwrap(), b"keep");
        write_json(&path, &changed()).unwrap();
        assert_eq!(load(&dir), changed());
        fs::remove_file(unrelated).unwrap();
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn concurrent_writers_publish_complete_json() {
        let dir = test_dir();
        let path = settings_path(&dir);
        std::thread::scope(|scope| {
            let path = &path;
            for i in 0..8 {
                scope.spawn(move || write_json(path, &vec![i; 1024]).unwrap());
            }
        });
        let values: Vec<i32> = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(values, vec![values[0]; 1024]);
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
