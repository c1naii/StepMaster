//! Built-in installer / uninstaller. Only the registered StepMaster.exe runs the installed app.
//! Install = copy self, Start menu + Desktop shortcuts, "Apps & features" entry.
use crate::util::{self, env_path, is_protected_path, psq, tr, Res};
use serde::Serialize;
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf, Prefix};
use std::process::{Child, Command, Stdio};
use tauri::{AppHandle, Emitter, Manager};
use winreg::enums::*;
use winreg::types::ToRegValue;
use winreg::{RegKey, RegValue};

const UNINSTALL_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\StepMaster";
const EXE_NAME: &str = "StepMaster.exe";
/// Shown as the developer in "Apps & features" (and as the company in the exe properties via tauri.conf.json).
const PUBLISHER: &str = "Cinailo Corp.";
const TASK_NAME: &str = "StepMaster";

fn norm(p: &Path) -> String {
    let path = p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase();
    path.strip_prefix(r"\\?\").unwrap_or(&path).to_owned()
}

/// Folder StepMaster is installed to (from the "Apps & features" entry), if it still exists.
pub fn installed_dir() -> Option<PathBuf> {
    let k = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(UNINSTALL_KEY, KEY_READ | KEY_WOW64_64KEY).ok()?;
    let dir: String = k.get_value("InstallLocation").ok()?;
    let p = PathBuf::from(dir);
    p.join(EXE_NAME).is_file().then_some(p)
}

fn is_installed_exe(exe: &Path, installed: Option<&Path>) -> bool {
    installed.is_some_and(|dir| norm(exe) == norm(&dir.join(EXE_NAME)))
}

static MODE: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

/// "setup" (not installed here), "uninstall" (--uninstall from the installed copy), "normal".
/// Computed once per process: args and the install location don't change while running.
pub fn mode() -> &'static str {
    MODE.get_or_init(compute_mode)
}

fn compute_mode() -> &'static str {
    // Debug/dev builds never show the installer.
    if cfg!(debug_assertions) {
        return "normal";
    }
    let Ok(exe) = std::env::current_exe() else { return "setup" };
    launch_mode(&exe, installed_dir().as_deref(), std::env::args().any(|a| a == "--uninstall"), std::env::args().any(|a| a == "--autostart"))
}

fn launch_mode(exe: &Path, installed: Option<&Path>, uninstall: bool, autostart: bool) -> &'static str {
    if is_installed_exe(exe, installed) {
        return if uninstall { "uninstall" } else { "normal" };
    }
    // An autostart task left by an older portable copy still opens the program normally.
    if autostart {
        return "normal";
    }
    "setup"
}

/// Ends other StepMaster processes started from `dir` (e.g. the installed copy sitting in the tray),
/// so its files can be replaced or removed and the single-instance guard doesn't catch the new one.
fn stop_instances_in(dir: &Path) -> Res<()> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let me = std::process::id();
    let want = norm(&dir.join(EXE_NAME));
    let mut sys = System::new();
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing().with_exe(UpdateKind::Always));
    let mut killed = false;
    for (pid, p) in sys.processes() {
        if pid.as_u32() != me && p.exe().map(|e| norm(e) == want).unwrap_or(false) {
            if !p.kill() {
                return Err(tr("Закройте установленный StepMaster и повторите", "Close the installed StepMaster and try again"));
            }
            killed = true;
        }
    }
    if killed {
        std::thread::sleep(std::time::Duration::from_millis(700));
    }
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallState {
    mode: String,
    default_dir: String,
    already_installed: Option<String>,
}

#[tauri::command]
pub fn install_state() -> InstallState {
    let pf = env_path("ProgramW6432").or_else(|| env_path("ProgramFiles")).unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
    InstallState {
        mode: mode().to_string(),
        default_dir: pf.join("StepMaster").to_string_lossy().to_string(),
        already_installed: installed_dir().map(|d| d.to_string_lossy().to_string()),
    }
}

/// Final install folder: always ends with "StepMaster" so nothing is ever dumped into a shared folder.
pub fn final_dir(chosen: &str) -> Res<PathBuf> {
    let p = PathBuf::from(chosen.trim().trim_matches('"'));
    let local = matches!(p.components().next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)));
    let invalid = p.components().any(|c| match c {
        Component::ParentDir => true,
        Component::Normal(name) => {
            let name = name.to_string_lossy();
            name.ends_with(['.', ' ']) || name.contains(['"', ':', '*', '?', '<', '>', '|'])
        }
        _ => false,
    });
    if !p.is_absolute() || !local || invalid {
        return Err(tr("Выберите папку на локальном диске", "Choose a folder on a local drive"));
    }
    let dir = if p.file_name().map(|n| n.to_string_lossy().eq_ignore_ascii_case("StepMaster")).unwrap_or(false) { p } else { p.join("StepMaster") };
    let n = norm(&dir);
    let win = norm(&util::system_root());
    // A downloaded installer can already be beside the older registered exe.
    let here = std::env::current_exe().ok().is_some_and(|exe| exe.parent().is_some_and(|d| norm(d) == n));
    if n.len() <= 3 || n == win || n.starts_with(&(win + "\\")) || (!here && is_protected_path(&dir)) {
        return Err(tr("В эту папку устанавливать нельзя", "Can't install into this folder"));
    }
    Ok(dir)
}

#[derive(Serialize, Clone)]
struct Progress {
    step: &'static str,
}

fn make_shortcut(lnk: &Path, target: &Path) -> Res<()> {
    if let Some(d) = lnk.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let script = format!(
        "$s = (New-Object -ComObject WScript.Shell).CreateShortcut({}); $s.TargetPath = {}; $s.WorkingDirectory = {}; $s.IconLocation = {}; $s.Description = 'StepMaster'; $s.Save()",
        psq(&lnk.to_string_lossy()),
        psq(&target.to_string_lossy()),
        psq(&target.parent().map(|p| p.to_string_lossy().to_string()).unwrap_or_default()),
        psq(&format!("{},0", target.to_string_lossy()))
    );
    util::ps(&script).map(|_| ())
}

fn desktop_dir() -> Option<PathBuf> {
    util::ps("[Environment]::GetFolderPath('Desktop')").ok().map(PathBuf::from).filter(|p| p.is_dir())
}

fn start_menu_lnk() -> PathBuf {
    env_path("ProgramData").unwrap_or_else(|| PathBuf::from(r"C:\ProgramData")).join(r"Microsoft\Windows\Start Menu\Programs\StepMaster.lnk")
}

fn rollback_error(error: &mut String, result: io::Result<()>) {
    if let Err(e) = result {
        error.push_str(&format!("\n{}: {e}", tr("Ошибка отката", "Rollback failed")));
    }
}

/// Stage on the target volume. A short write or full disk must never touch the working exe.
/// Keep the previous file until registration, shortcuts and process creation have succeeded.
fn install_copy(src: &Path, dir: &Path, stop: impl FnOnce() -> Res<()>, finish: impl FnOnce(&Path) -> Res<()>) -> Res<()> {
    if dir.ancestors().any(|p| p.exists() && crate::fsops::is_reparse_path(p)) {
        return Err(tr("Выберите папку без ссылок", "Choose a folder without links"));
    }
    let dest = dir.join(EXE_NAME);
    if norm(src) == norm(&dest) {
        stop()?;
        return finish(&dest);
    }
    let created = !dir.exists();
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", tr("Не удалось создать папку", "Couldn't create the folder")))?;
    let staging = dir.join(format!(".stepmaster-setup-{}", std::process::id()));
    fs::create_dir(&staging).map_err(|e| e.to_string())?;
    let next = staging.join(EXE_NAME);
    let previous = staging.join("previous.exe");
    let result = (|| {
        let copy = || -> io::Result<()> {
            let mut input = fs::File::open(src)?;
            let mut output = fs::File::create_new(&next)?;
            let size = input.metadata()?.len();
            if size == 0 || io::copy(&mut input, &mut output)? != size {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
            }
            output.sync_all()
        };
        copy().map_err(|e| format!("{}: {e}", tr("Не удалось скопировать файл", "Couldn't copy the file")))?;
        let upgrade = dest.try_exists().map_err(|e| e.to_string())?;
        if upgrade && (!dest.is_file() || crate::fsops::is_reparse_path(&dest)) {
            return Err(tr("Недопустимый путь к StepMaster.exe", "Invalid StepMaster.exe path"));
        }
        stop()?;
        if upgrade {
            fs::rename(&dest, &previous).map_err(|e| format!("{}: {e}", tr("Закройте установленный StepMaster и повторите", "Close the installed StepMaster and try again")))?;
        }
        let swap = fs::rename(&next, &dest);
        let swapped = swap.is_ok();
        if let Err(mut error) = swap.map_err(|e| e.to_string()).and_then(|_| finish(&dest)) {
            if upgrade {
                rollback_error(&mut error, fs::rename(&previous, &dest));
            } else if swapped {
                rollback_error(&mut error, fs::remove_file(&dest));
            }
            return Err(error);
        }
        if upgrade {
            let _ = fs::remove_file(&previous);
        }
        Ok(())
    })();
    let _ = fs::remove_file(next);
    // Never remove a backup that failed to move back.
    let _ = fs::remove_dir(staging);
    if created && result.is_err() {
        let _ = fs::remove_dir(dir);
    }
    result
}

fn registration(exe: &Path) -> Res<[(&'static str, RegValue); 9]> {
    let size_kb = (fs::metadata(exe).map_err(|e| e.to_string())?.len() / 1024) as u32;
    let dir = exe.parent().ok_or_else(|| tr("Нет папки установки", "Missing install folder"))?;
    Ok([
        ("DisplayName", "StepMaster".to_reg_value()),
        ("DisplayVersion", env!("CARGO_PKG_VERSION").to_reg_value()),
        ("Publisher", PUBLISHER.to_reg_value()),
        ("InstallLocation", dir.as_os_str().to_reg_value()),
        ("DisplayIcon", format!("{},0", exe.display()).to_reg_value()),
        ("UninstallString", format!("\"{}\" --uninstall", exe.display()).to_reg_value()),
        ("EstimatedSize", size_kb.to_reg_value()),
        ("NoModify", 1u32.to_reg_value()),
        ("NoRepair", 1u32.to_reg_value()),
    ])
}

fn register(exe: &Path, finish: impl FnOnce() -> Res<()>) -> Res<()> {
    let values = registration(exe)?;
    let machine = RegKey::predef(HKEY_LOCAL_MACHINE);
    let (key, disposition) = machine.create_subkey_with_flags(UNINSTALL_KEY, KEY_READ | KEY_WRITE | KEY_WOW64_64KEY).map_err(|e| e.to_string())?;
    let mut undo = Vec::new();
    let result = (|| {
        for (name, value) in values {
            let old = match key.get_raw_value(name) {
                Ok(old) => Some(old),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.to_string()),
            };
            key.set_raw_value(name, &value).map_err(|e| e.to_string())?;
            undo.push((name, old));
        }
        finish()
    })();
    result.map_err(|mut error| {
        if disposition == REG_CREATED_NEW_KEY {
            drop(key);
            rollback_error(&mut error, machine.delete_subkey_with_flags(UNINSTALL_KEY, KEY_WOW64_64KEY));
        } else {
            for (name, old) in undo {
                rollback_error(&mut error, match old {
                    Some(value) => key.set_raw_value(name, &value),
                    None => key.delete_value(name),
                });
            }
        }
        error
    })
}

/// A user-created shortcut with the same name may point to an unrelated application.
fn shortcut_target(link: &Path) -> Res<Option<PathBuf>> {
    if !link.try_exists().map_err(|e| e.to_string())? {
        return Ok(None);
    }
    if !link.is_file() || crate::fsops::is_reparse_path(link) {
        return Err(format!("{}: {}", tr("Недопустимый ярлык", "Invalid shortcut"), link.display()));
    }
    let script = format!("(New-Object -ComObject WScript.Shell).CreateShortcut({}).TargetPath", psq(&link.to_string_lossy()));
    util::ps(&script).map(|target| Some(PathBuf::from(target)))
}

fn shortcuts(links: &[PathBuf], exe: &Path, previous: Option<&Path>, finish: impl FnOnce() -> Res<()>) -> Res<()> {
    let mut undo = Vec::new();
    let result = (|| {
        for link in links {
            let old = if let Some(target) = shortcut_target(link)? {
                if norm(&target) != norm(exe) && !is_installed_exe(&target, previous) {
                    return Err(format!("{}: {}", tr("Ярлык уже занят", "Shortcut already in use"), link.display()));
                }
                Some(fs::read(link).map_err(|e| e.to_string())?)
            } else {
                None
            };
            undo.push((link, old));
            make_shortcut(link, exe)?;
        }
        finish()
    })();
    result.map_err(|mut error| {
        for (link, old) in undo {
            match old {
                Some(bytes) => rollback_error(&mut error, fs::write(link, bytes)),
                None if link.exists() => rollback_error(&mut error, fs::remove_file(link)),
                None => {}
            }
        }
        error
    })
}

#[tauri::command]
pub async fn install_run(app: AppHandle, dir: String, desktop: bool, start_menu: bool) -> Res<()> {
    if mode() != "setup" {
        return Err(tr("Установка не требуется", "No installation needed"));
    }
    if !util::is_admin() {
        return Err(util::need_admin());
    }
    let target_dir = final_dir(&dir)?;
    let app2 = app.clone();
    util::blocking(move || {
        let emit = |s: &'static str| {
            let _ = app2.emit("install://progress", Progress { step: s });
        };
        let src = std::env::current_exe().map_err(|e| e.to_string())?;
        let previous = installed_dir();
        let mut links = Vec::new();
        if start_menu {
            links.push(start_menu_lnk());
        }
        if desktop {
            let dir = desktop_dir().ok_or_else(|| tr("Рабочий стол недоступен", "Desktop unavailable"))?;
            links.push(dir.join("StepMaster.lnk"));
        }
        emit("copy");
        let stop = || {
            if let Some(dir) = &previous {
                stop_instances_in(dir)?;
            }
            Ok(())
        };
        install_copy(&src, &target_dir, stop, |dest| {
            emit("register");
            register(dest, || {
                emit("shortcuts");
                shortcuts(&links, dest, previous.as_deref(), || {
                    emit("launch");
                    Command::new(dest)
                        .arg(format!("--wait-pid={}", std::process::id()))
                        .spawn()
                        .map(|_| ())
                        .map_err(|e| format!("{}: {e}", tr("Не удалось запустить программу", "Couldn't start the program")))
                })
            })
        })
    })
    .await?;
    app.exit(0);
    Ok(())
}

#[tauri::command]
pub async fn uninstall_run(app: AppHandle, remove_data: bool) -> Res<()> {
    if mode() != "uninstall" {
        return Err(tr("Удаление недоступно", "Uninstall isn't available"));
    }
    if !util::is_admin() {
        return Err(util::need_admin());
    }
    // A different setup may have finished while the uninstall window was open.
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let install_dir = installed_dir().filter(|d| is_installed_exe(&exe, Some(d)))
        .ok_or_else(|| tr("Программа не установлена", "The program isn't installed"))?;
    let state_dir = app.state::<crate::AppState>().data_dir.clone();
    let app2 = app.clone();
    util::blocking(move || {
        let data = remove_data.then_some(state_dir.as_path());
        validate_cleanup(&install_dir, data)?;
        stop_instances_in(&install_dir)?;
        // No background rotation or game-mode changes can race restoration now. Keep the
        // installed app and all recovery data available on failure so the user can retry.
        crate::games::revert_quiet(&state_dir)?;
        crate::wallpaper::restore_if_ours(&app2, remove_data)?;
        crate::settings::delete_task(TASK_NAME)?;
        crate::settings::delete_task(crate::notify::TASK_NAME)?;
        let desktop = desktop_dir().map(|d| d.join("StepMaster.lnk"));
        for link in std::iter::once(start_menu_lnk()).chain(desktop) {
            if shortcut_target(&link)?.is_some_and(|target| norm(&target) == norm(&exe)) {
                fs::remove_file(&link).map_err(|e| e.to_string())?;
            }
        }
        start_cleanup(&install_dir, data, std::process::id(), || {
            RegKey::predef(HKEY_LOCAL_MACHINE).delete_subkey_with_flags(UNINSTALL_KEY, KEY_WOW64_64KEY).map_err(|e| e.to_string())
        })?;
        if remove_data {
            crate::journal::remove_store();
        }
        Ok(())
    })
    .await?;
    app.exit(0);
    Ok(())
}

fn validate_cleanup(install: &Path, data: Option<&Path>) -> Res<()> {
    if norm(&final_dir(&install.to_string_lossy())?) != norm(install) || crate::fsops::is_reparse_path(install) {
        return Err(tr("Недопустимая папка установки", "Invalid install folder"));
    }
    if let Some(dir) = data {
        if !norm(dir).ends_with(r"\com.stepmaster.app") || is_protected_path(dir) || crate::fsops::is_reparse_path(dir) {
            return Err(tr("Недопустимая папка данных", "Invalid data folder"));
        }
    }
    Ok(())
}

/// The running exe and WebView files stay locked until exit. The helper waits for a commit
/// signal, so failure to start it or remove the registry entry never strands a partial cleanup.
fn start_cleanup(install: &Path, data: Option<&Path>, parent: u32, unregister: impl FnOnce() -> Res<()>) -> Res<Child> {
    use std::os::windows::process::CommandExt;
    validate_cleanup(install, data)?;
    // Literal paths avoid cmd.exe expanding %variables% in folder names. Never recurse
    // into the install or app data root, even when "remove data" was explicitly selected.
    let script = format!(r#"
if ([Console]::ReadLine() -ne 'commit') {{ exit 1 }}
if ({parent} -gt 0) {{ Wait-Process -Id {parent} -Timeout 30 -ErrorAction SilentlyContinue }}
function Remove-StepMasterFiles($root, $files, $folders) {{
    if (!$root -or ![IO.Directory]::Exists($root)) {{ return }}
    if ([IO.File]::GetAttributes($root) -band [IO.FileAttributes]::ReparsePoint) {{ return }}
    foreach ($name in $files) {{
        $path = [IO.Path]::Combine($root, $name)
        if ([IO.File]::Exists($path)) {{
            try {{ [IO.File]::Delete($path) }} catch {{ $script:retry = $true }}
        }}
    }}
    foreach ($name in $folders) {{
        $path = [IO.Path]::Combine($root, $name)
        if ([IO.Directory]::Exists($path) -and !([IO.File]::GetAttributes($path) -band [IO.FileAttributes]::ReparsePoint)) {{
            try {{ [IO.Directory]::Delete($path, $true) }} catch {{ $script:retry = $true }}
        }}
    }}
    try {{ [IO.Directory]::Delete($root) }} catch {{ }}
}}
for ($i=0; $i -lt 40; $i++) {{
    $script:retry = $false
    Remove-StepMasterFiles {} @('StepMaster.exe','StepMaster.exe.old','StepMaster.exe.new') @()
    Remove-StepMasterFiles {} @('settings.json','game-mode.json','autosort.json','history.json','diagnostics.json','journal.json','journal.bad.json','wallpaper.json','seen-version.txt','winget-export.json') @('EBWebView','wallpapers')
    if (!$script:retry) {{ exit 0 }}
    Start-Sleep -Milliseconds 500
}}
exit 1
"#, psq(&install.to_string_lossy()), data.map(|d| psq(&d.to_string_lossy())).unwrap_or_else(|| "$null".into()));
    let mut child = Command::new(util::sys_tool("powershell.exe"))
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .current_dir(util::system_root())
        .stdin(Stdio::piped())
        .creation_flags(util::CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| e.to_string())?;
    unregister()?;
    child.stdin.take().unwrap().write_all(b"commit\r\n").map_err(|e| e.to_string())?;
    Ok(child)
}

/// After a self-update the installed copy refreshes its version and developer in "Apps & features".
pub fn refresh_registered_version() {
    if cfg!(debug_assertions) || mode() != "normal" {
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    if !is_installed_exe(&exe, installed_dir().as_deref()) {
        return;
    }
    if let Ok(k) = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(UNINSTALL_KEY, KEY_READ | KEY_WRITE | KEY_WOW64_64KEY) {
        let _ = k.set_value("DisplayVersion", &env!("CARGO_PKG_VERSION").to_string());
        let _ = k.set_value("Publisher", &PUBLISHER.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_dir_rules() {
        assert_eq!(final_dir(r"C:\Program Files\StepMaster").unwrap(), PathBuf::from(r"C:\Program Files\StepMaster"));
        assert_eq!(final_dir(r"D:\Programs").unwrap(), PathBuf::from(r"D:\Programs\StepMaster"));
        assert_eq!(final_dir(r#""D:\Games""#).unwrap(), PathBuf::from(r"D:\Games\StepMaster"));
        assert!(final_dir("relative\\path").is_err());
        assert!(final_dir(r"\\server\share").is_err());
        assert!(final_dir(r"C:\Windows").is_err());
        assert!(final_dir(r"C:\Foo\..\Windows").is_err());
        assert!(final_dir(r"C:\Windows\System32").is_err());
        assert!(final_dir("").is_err());
    }

    #[test]
    fn upgrade_rolls_back_and_guards_uninstall() {
        let root = std::env::temp_dir().join(format!("sm-install-{}", std::process::id()));
        let dir = root.join("StepMaster");
        fs::create_dir_all(&root).unwrap();
        let src = root.join("new.exe");
        fs::write(&src, b"old").unwrap();
        install_copy(&src, &dir, || Ok(()), |_| Ok(())).unwrap();
        fs::write(&src, b"new").unwrap();
        assert!(install_copy(&src, &dir, || Ok(()), |_| Err("register".into())).is_err());
        let exe = dir.join(EXE_NAME);
        assert_eq!(fs::read(&exe).unwrap(), b"old");
        install_copy(&src, &dir, || Ok(()), |p| registration(p).map(|_| ())).unwrap();
        assert_eq!(fs::read(&exe).unwrap(), b"new");
        assert!(validate_cleanup(&dir, Some(&root)).is_err());
        assert!(validate_cleanup(&root, None).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    /// Runs the real cleanup command on temp folders while a WebView-like file stays locked for a while.
    /// `cargo test --lib cleanup_command_runs -- --ignored`
    #[test]
    #[ignore]
    fn cleanup_command_runs() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = std::env::temp_dir().join(format!("sm-uninstall-test-{}", std::process::id()));
        let inst = root.join("StepMaster");
        let data = root.join("com.stepmaster.app");
        let keep = root.join("Keep").join("StepMaster");
        std::fs::create_dir_all(data.join(r"EBWebView\Default")).unwrap();
        std::fs::create_dir_all(&inst).unwrap();
        std::fs::create_dir_all(&keep).unwrap();
        std::fs::write(inst.join(EXE_NAME), b"x").unwrap();
        std::fs::write(inst.join("StepMaster.exe.old"), b"x").unwrap();
        std::fs::write(keep.join(EXE_NAME), b"x").unwrap();
        std::fs::write(keep.join("my-notes.txt"), b"x").unwrap();
        std::fs::write(data.join("settings.json"), b"x").unwrap();
        std::fs::write(data.join(r"EBWebView\Default\lock.db"), b"x").unwrap();
        // Hold the file without share-delete, like a WebView2 helper still running.
        let locked = std::fs::OpenOptions::new().read(true).share_mode(0).open(data.join(r"EBWebView\Default\lock.db")).unwrap();
        let mut a = start_cleanup(&inst, Some(&data), 0, || Ok(())).unwrap();
        let mut b = start_cleanup(&keep, None, 0, || Ok(())).unwrap();
        std::thread::sleep(std::time::Duration::from_secs(4));
        drop(locked);
        a.wait().unwrap();
        b.wait().unwrap();
        assert!(!inst.exists(), "install folder removed");
        assert!(!data.exists(), "data folder removed after the lock was released");
        assert!(keep.join("my-notes.txt").exists() && !keep.join(EXE_NAME).exists(), "foreign files kept");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn actual_package_modes() {
        let dir = Path::new(r"C:\Program Files\StepMaster");
        let exe = dir.join(EXE_NAME);
        assert_eq!(launch_mode(&exe, None, false, false), "setup");
        assert_eq!(launch_mode(Path::new(r"D:\Downloads\StepMaster.exe"), Some(dir), false, false), "setup");
        assert_eq!(launch_mode(&exe, Some(dir), false, false), "normal");
        assert_eq!(launch_mode(&exe, Some(dir), true, false), "uninstall");
    }

    /// Use the signed build for the copy, registration metadata and shortcut, in a disposable tree.
    #[test]
    #[ignore]
    fn release_installer_cycle() {
        let root = std::env::temp_dir().join(format!("sm-cycle-{}-тест", std::process::id()));
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../release/StepMaster.exe");
        let dir = root.join("StepMaster");
        let link = root.join("StepMaster.lnk");
        fs::create_dir(&root).unwrap();
        let bytes = fs::read(&src).unwrap();
        assert_eq!(&bytes[..2], b"MZ");
        for _ in 0..2 {
            install_copy(&src, &dir, || Ok(()), |p| {
                assert_eq!(fs::read(p).unwrap(), bytes);
                assert_eq!(registration(p)?[1].1.bytes, env!("CARGO_PKG_VERSION").to_reg_value().bytes);
                shortcuts(std::slice::from_ref(&link), p, None, || Ok(()))
            }).unwrap();
            assert!(is_installed_exe(&shortcut_target(&link).unwrap().unwrap(), Some(&dir)));
        }
        let mut helper = start_cleanup(&dir, None, 0, || Ok(())).unwrap();
        assert!(helper.wait().unwrap().success());
        assert!(!dir.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn debug_builds_never_show_setup() {
        assert_eq!(mode(), "normal");
    }
}
