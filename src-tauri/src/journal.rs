//! "What StepMaster changed": every change to the system is written here, with what is needed
//! to put it back. Entries without `undo` are for information only (cleanup, uninstall…).
use crate::settings::write_json;
use crate::util::{self, psq, tr, Res};
use crate::AppState;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager};

const MAX_ENTRIES: usize = 300;
static LOCK: Mutex<()> = Mutex::new(());
pub(crate) type Move = (String, String);

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Undo {
    /// Previous start type, as `sc config` takes it: auto / delayed-auto / demand / disabled.
    ServiceMode { name: String, mode: String },
    /// Start (true) or stop (false) the service again.
    ServiceRun { name: String, run: bool },
    Startup { id: String, enabled: bool },
    /// Per adapter (ifIndex): the static DNS list it had, or "" for automatic (DHCP).
    Dns { adapters: Vec<(u32, String)> },
    /// Firewall profile name → was it on.
    Firewall { profiles: Vec<(String, bool)> },
    /// Previous registry value of the GPU preference for this exe (None = there was none).
    GpuPref { exe: String, value: Option<String> },
    GameMode,
    /// Power plan GUID that was active before.
    Power { guid: String },
    /// Previous ProxyEnable value (HKCU Internet Settings).
    Proxy { enable: u32 },
    /// Previous refresh rate of a monitor (GDI device name, e.g. \\.\DISPLAY1).
    Refresh { device: String, hz: u32 },
    /// Files auto-sort moved: (where it was, where it is now).
    Moves { moves: Vec<Move> },
}

/// Written before a batch starts and removed when its actual results are saved.
/// An interrupted pass can be reconciled without repeating any filesystem operation.
#[derive(Serialize, Deserialize, Clone, Debug)]
enum Pending {
    Sort(Vec<Move>),
    Restore(Vec<Move>),
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub id: u64,
    /// Unix seconds.
    pub at: u64,
    /// What happened; the UI turns it into text (journal.kinds.<kind>).
    pub kind: String,
    /// What it happened to (service, program, file…), shown as is.
    pub target: String,
    /// Extra value for the text (new mode, size…).
    pub detail: String,
    pub undo: Option<Undo>,
    pub reverted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending: Option<Pending>,
    /// Partial undo. Keep new downloads out of a batch the user is retrying.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    returned: Option<usize>,
}

fn system_store() -> Option<PathBuf> {
    let drive = util::system_root().ancestors().last()?.to_path_buf();
    Some(drive.join("ProgramData").join("StepMaster"))
}

/// The journal holds commands that run elevated on "Put back", so it must not live in the
/// user's own (writable without admin rights) data folder: it goes to C:\ProgramData\StepMaster,
/// owned by Administrators, writable only by Administrators and SYSTEM.
fn secure_dir() -> Option<PathBuf> {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    if let Some(dir) = DIR.get() {
        return Some(dir.clone());
    }
    let dir = system_store()?;
    std::fs::create_dir_all(&dir).ok()?;
    if dir.ancestors().any(crate::fsops::is_reparse_path) {
        return None;
    }
    let d = dir.to_str()?;
    // Inheritance flags belong on the directory. Applying them recursively can
    // leave an existing journal with no effective read permission (error 5).
    icacls(&[d, "/setowner", "*S-1-5-32-544", "/L", "/Q"])?;
    icacls(&[d, "/inheritance:r", "/grant:r", "*S-1-5-32-544:(OI)(CI)F",
        "*S-1-5-18:(OI)(CI)F", "*S-1-5-32-545:(OI)(CI)RX", "/L", "/Q"])?;
    inherit_journal_acl(&dir)?;
    let _ = DIR.set(dir.clone());
    Some(dir)
}

fn icacls(args: &[&str]) -> Option<()> {
    util::run_hidden("icacls.exe", args).ok()?.0.then_some(())
}

fn inherit_journal_acl(dir: &Path) -> Option<()> {
    use std::os::windows::fs::MetadataExt;
    // Directory enumeration works even when opening the old file is denied.
    for entry in std::fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        if !entry.file_name().eq_ignore_ascii_case("journal.json") {
            continue;
        }
        let md = entry.metadata().ok()?;
        if !md.is_file() || md.file_attributes() & 0x400 != 0 {
            return None;
        }
        let path = entry.path();
        let file = path.to_str()?;
        if icacls(&[file, "/reset", "/L", "/Q"]).is_none() {
            if !util::run_hidden("takeown.exe", &["/F", file, "/A"]).ok()?.0 {
                return None;
            }
            icacls(&[file, "/reset", "/L", "/Q"])?;
        }
        if util::is_admin() {
            icacls(&[file, "/setowner", "*S-1-5-32-544", "/L", "/Q"])?;
        }
    }
    Some(())
}

/// An elevated instance must never fall back to undo commands from a user-writable file.
fn path(dir: &Path) -> Res<PathBuf> {
    if cfg!(test) || !util::is_admin() {
        return Ok(dir.join("journal.json"));
    }
    secure_dir().filter(|d| !d.ancestors().any(crate::fsops::is_reparse_path))
        .map(|d| d.join("journal.json"))
        .ok_or_else(|| tr("Защищённый журнал недоступен", "The protected journal is unavailable"))
}

/// Uninstall must not recursively change ACLs or delete unrelated files in ProgramData.
pub fn remove_store() {
    let _g = LOCK.lock();
    if let Some(dir) = system_store().filter(|_| util::is_admin()) {
        remove_store_at(&dir);
    }
}

fn remove_store_at(dir: &Path) {
    if dir.ancestors().any(crate::fsops::is_reparse_path) {
        return;
    }
    for name in ["journal.json", "journal.bad.json", "journal.tmp"] {
        let p = dir.join(name);
        if !crate::fsops::is_reparse_path(&p) && p.is_file() {
            let _ = std::fs::remove_file(p);
        }
    }
    let _ = std::fs::remove_dir(dir); // only succeeds if empty
}

fn save(dir: &Path, list: &[Entry]) -> Res<()> {
    write_json(&path(dir)?, &list)
        .map_err(|e| format!("{} {e}", tr("Не удалось сохранить журнал.", "Could not save the journal.")))
}

/// Called under LOCK. A missing journal is new. Never replace an unreadable one with an empty list.
fn load(dir: &Path) -> Res<Vec<Entry>> {
    let p = path(dir)?;
    let text = match std::fs::read_to_string(&p) {
        Ok(s) => s,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{} {e}", tr("Не удалось прочитать журнал.", "Could not read the journal."))),
    };
    let mut list: Vec<Entry> = serde_json::from_str(&text)
        .map_err(|_| tr("Не удалось разобрать журнал. Файл оставлен без изменений.", "Cannot read the journal. The file was left unchanged."))?;
    while let Some(i) = list.iter().position(|e| e.pending.is_some()) {
        finish_batch(&mut list, i, |from, to| {
            // A crash between the two writes. Only count moves with both endpoints confirmed.
            matches!(std::fs::symlink_metadata(from), Err(e) if e.kind() == ErrorKind::NotFound)
                && std::fs::symlink_metadata(to).is_ok_and(|m| m.is_file())
        })?;
    }
    Ok(list)
}

/// Marks every not yet reverted entry with this kind of undo as reverted (e.g. game mode was
/// turned off on its own page, so older "turn it off" rows must not offer it again).
pub fn mark_reverted(dir: &Path, which: impl Fn(&Undo) -> bool) -> Res<()> {
    let _g = LOCK.lock();
    let mut list = load(dir)?;
    let mut changed = false;
    for e in list.iter_mut().filter(|e| !e.reverted && e.undo.as_ref().is_some_and(&which)) {
        e.reverted = true;
        changed = true;
    }
    if changed {
        save(dir, &list)?;
    }
    Ok(())
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[cfg(test)]
fn add_at(dir: &Path, kind: &str, target: &str, detail: &str, undo: Option<Undo>) {
    try_add_at(dir, kind, target, detail, undo).unwrap();
}

pub fn try_add_at(dir: &Path, kind: &str, target: &str, detail: &str, undo: Option<Undo>) -> Res<()> {
    let _g = LOCK.lock();
    let mut list = load(dir)?;
    let id = next_id(&list)?;
    list.insert(0, Entry {
        id, at: now(), kind: kind.into(), target: target.into(), detail: detail.into(), undo,
        reverted: false, pending: None, returned: None,
    });
    list.truncate(MAX_ENTRIES);
    save(dir, &list)
}

fn next_id(list: &[Entry]) -> Res<u64> {
    list.iter().map(|e| e.id).max().unwrap_or(0).checked_add(1)
        .ok_or_else(|| tr("Некорректный номер записи журнала", "Invalid journal entry number"))
}

/// Commit only moves Windows actually performed. In particular, a failed attempt must never
/// create an undo entry pointing at somebody else's file that won a name collision.
fn finish_batch(list: &mut Vec<Entry>, i: usize, mut moved: impl FnMut(&Path, &Path) -> bool) -> Res<usize> {
    let invalid = || tr("Неверная запись перемещения", "Invalid move entry");
    let mut e = list.remove(i);
    let Some(Undo::Moves { moves }) = &mut e.undo else { return Err(invalid()) };
    let n = match e.pending.take().ok_or_else(invalid)? {
        Pending::Sort(batch) => {
            let before = moves.len();
            moves.extend(batch.into_iter().filter(|(a, b)| moved(Path::new(a), Path::new(b))));
            let n = moves.len() - before;
            if n == 0 {
                if before > 0 {
                    list.insert(i, e);
                }
                return Ok(0);
            }
            e.detail = moves.len().to_string();
            e.at = now();
            n
        }
        Pending::Restore(batch) => {
            let mut returned: HashSet<String> = batch.into_iter()
                .filter(|(a, b)| moved(Path::new(a), Path::new(b))).map(|(a, _)| a).collect();
            let before = moves.len();
            moves.retain(|(_, current)| !returned.remove(current));
            let n = before - moves.len();
            let total = e.returned.unwrap_or(0).saturating_add(n);
            e.reverted = moves.is_empty();
            e.returned = (!e.reverted).then_some(total);
            e.detail = if e.reverted { total } else { moves.len() }.to_string();
            list.insert(i, e);
            return Ok(n);
        }
    };
    list.insert(0, e);
    list.truncate(MAX_ENTRIES);
    Ok(n)
}

/// Hold the same journal lock from the write-ahead record through finalization, in both directions.
/// The caller already holds the auto-sort lock, so no new sort can join a batch during undo.
fn run_batch(dir: &Path, list: &mut Vec<Entry>, i: usize, move_file: impl FnMut(&Path, &Path) -> bool) -> Res<usize> {
    save(dir, list)?;
    let count = finish_batch(list, i, move_file)?;
    save(dir, list)?;
    Ok(count)
}

/// Merge recent batches from the same folder, except entries the user has started to undo.
pub(crate) fn sort_at(
    dir: &Path, target: &str, batch: Vec<Move>, window: u64, max: usize, move_file: impl FnMut(&Path, &Path) -> bool,
) -> Res<usize> {
    let _g = LOCK.lock();
    let mut list = load(dir)?;
    let t = now();
    let previous = list.iter().position(|e| e.kind == "autosort" && e.target == target);
    let i = if let Some(i) = previous.filter(|&i| {
        let e = &list[i];
        !e.reverted && e.returned.is_none() && t.saturating_sub(e.at) < window
            && matches!(&e.undo, Some(Undo::Moves { moves }) if moves.len() + batch.len() <= max)
    }) {
        i
    } else {
        let id = next_id(&list)?;
        list.insert(0, Entry {
            id, at: t, kind: "autosort".into(), target: target.into(), detail: "0".into(),
            undo: Some(Undo::Moves { moves: Vec::new() }), reverted: false, pending: None, returned: None,
        });
        0
    };
    list[i].pending = Some(Pending::Sort(batch));
    run_batch(dir, &mut list, i, move_file)
}

pub(crate) fn restore_at(
    dir: &Path, id: u64, prepare: impl FnOnce(&[Move]) -> Res<Vec<Move>>, move_file: impl FnMut(&Path, &Path) -> bool,
) -> Res<Vec<Entry>> {
    let _g = LOCK.lock();
    let mut list = load(dir)?;
    let i = list.iter().position(|e| e.id == id).ok_or_else(|| tr("Запись не найдена", "Entry not found"))?;
    if list[i].reverted {
        return Ok(list);
    }
    let Some(Undo::Moves { moves }) = &list[i].undo else {
        return Err(tr("Неверная запись перемещения", "Invalid move entry"));
    };
    let count = moves.len();
    list[i].pending = Some(Pending::Restore(prepare(moves)?));
    let returned = run_batch(dir, &mut list, i, move_file)?;
    if returned < count {
        let left = count - returned;
        return Err(tr(
            &format!("Возвращено файлов: {returned} из {count}. Осталось: {left}. Проверьте доступ к файлам и повторите отмену."),
            &format!("Restored {returned} of {count} files. Remaining: {left}. Check file access and retry."),
        ));
    }
    Ok(list)
}

pub fn add(app: &AppHandle, kind: &str, target: &str, detail: &str, undo: Option<Undo>) {
    // The operation has already completed. Report a journal failure separately so that
    // the UI does not prompt the user to repeat the original system command.
    if let Err(e) = try_add_at(&app.state::<AppState>().data_dir, kind, target, detail, undo) {
        let _ = app.emit("journal://error", e);
    }
}

#[tauri::command]
pub async fn journal_get(state: tauri::State<'_, AppState>) -> Res<Vec<Entry>> {
    let dir = state.data_dir.clone();
    util::blocking(move || {
        let _g = LOCK.lock();
        load(&dir)
    }).await
}

#[tauri::command]
pub async fn journal_revert(app: AppHandle, id: u64) -> Res<Vec<Entry>> {
    let dir = app.state::<AppState>().data_dir.clone();
    util::blocking(move || {
        // One "Put back" at a time: a double click must not undo the same thing twice.
        static REVERT: Mutex<()> = Mutex::new(());
        let _r = REVERT.lock();
        let undo = {
            let _g = LOCK.lock();
            let list = load(&dir)?;
            let entry = list.iter().find(|e| e.id == id).ok_or_else(|| tr("Запись не найдена", "Entry not found"))?;
            if entry.reverted {
                return Ok(list);
            }
            entry.undo.clone().ok_or_else(|| tr("Это действие нельзя отменить", "This action can't be undone"))?
        };
        // Re-read the full row under the sort lock: another pass could have just merged files.
        if matches!(undo, Undo::Moves { .. }) {
            return crate::autosort::undo_moves(&dir, id);
        }
        apply(&dir, &undo)?;
        let _g = LOCK.lock();
        let mut list = load(&dir)?;
        if let Some(e) = list.iter_mut().find(|e| e.id == id) {
            e.reverted = true;
        }
        save(&dir, &list)?;
        Ok(list)
    })
    .await
}

fn need_admin() -> Res<()> {
    if util::is_admin() {
        Ok(())
    } else {
        Err(util::need_admin())
    }
}

fn apply(dir: &Path, undo: &Undo) -> Res<()> {
    match undo {
        Undo::ServiceMode { name, mode } => {
            need_admin()?;
            // Same rules as the forward action: never touch services Windows depends on.
            if crate::services::is_critical(name) {
                return Err(tr("Эта служба важна для Windows — менять её нельзя", "This service is critical for Windows"));
            }
            if !crate::services::valid_name(name) || !["auto", "delayed-auto", "demand", "disabled"].contains(&mode.as_str()) {
                return Err(tr("Неверная запись", "Invalid entry"));
            }
            let (ok, out, err) = util::run_hidden("sc.exe", &["config", name, "start=", mode])?;
            if ok {
                Ok(())
            } else {
                Err(format!("{} {}", out.trim(), err.trim()).trim().to_string())
            }
        }
        Undo::ServiceRun { name, run } => {
            need_admin()?;
            if !crate::services::valid_name(name) || crate::services::is_critical(name) {
                return Err(tr("Неверная запись", "Invalid entry"));
            }
            let cmd = if *run { format!("Start-Service -Name {}", psq(name)) } else { format!("Stop-Service -Name {} -Force", psq(name)) };
            util::ps_timeout(&cmd, 60).map(|_| ())
        }
        Undo::Startup { id, enabled } => crate::startup::set_enabled(id, *enabled),
        Undo::Dns { adapters } => {
            need_admin()?;
            let mut script = String::new();
            for (idx, ns) in adapters {
                let servers: Vec<String> = ns
                    .split([',', ' '])
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && s.parse::<std::net::IpAddr>().is_ok())
                    .map(psq)
                    .collect();
                if servers.is_empty() {
                    script.push_str(&format!("Set-DnsClientServerAddress -InterfaceIndex {idx} -ResetServerAddresses; "));
                } else {
                    script.push_str(&format!("Set-DnsClientServerAddress -InterfaceIndex {idx} -ServerAddresses @({}); ", servers.join(",")));
                }
            }
            script.push_str("Clear-DnsClientCache");
            util::ps_timeout(&script, 60).map(|_| ())
        }
        Undo::Firewall { profiles } => {
            need_admin()?;
            let mut script = String::new();
            for (name, on) in profiles {
                if !["Domain", "Private", "Public"].contains(&name.as_str()) {
                    continue;
                }
                script.push_str(&format!("Set-NetFirewallProfile -Profile {name} -Enabled {}; ", if *on { "True" } else { "False" }));
            }
            if script.is_empty() {
                return Ok(());
            }
            util::ps_timeout(&script, 60).map(|_| ())
        }
        Undo::Moves { .. } => Err(tr("Нужен номер записи журнала", "A journal entry ID is required")),
        Undo::GpuPref { exe, value } => crate::games::gpu_pref_restore(exe, value.as_deref()),
        Undo::Power { guid } => {
            if guid.len() != 36 || !guid.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
                return Err(tr("Неверная запись", "Invalid entry"));
            }
            let (ok, _, err) = util::run_hidden("powercfg.exe", &["/setactive", guid])?;
            if ok { Ok(()) } else { Err(err) }
        }
        Undo::Proxy { enable } => crate::diagnostics::set_proxy_enable(*enable),
        Undo::Refresh { device, hz } => crate::display::set_rate(device, *hz).map(|_| ()),
        Undo::GameMode => {
            if !crate::games::is_active(dir) {
                return Err(tr("Игровой режим уже выключен", "Game mode is already off"));
            }
            crate::games::revert_at(dir).map(|_| ())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repair_denied_journal_preserves_history() {
        let dir = std::env::temp_dir().join(format!("sm-acl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        add_at(&dir, "cleanup", "", "42", None);
        let file = path(&dir).unwrap();
        let bytes = std::fs::read(&file).unwrap();
        icacls(&[file.to_str().unwrap(), "/inheritance:r", "/Q"]).unwrap();
        let denied = std::fs::read(&file);
        inherit_journal_acl(&dir).unwrap();
        assert_eq!(denied.unwrap_err().kind(), ErrorKind::PermissionDenied);
        assert_eq!(std::fs::read(file).unwrap(), bytes);
        assert_eq!(load(&dir).unwrap()[0].detail, "42");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn add_keeps_newest_first_and_caps() {
        let dir = std::env::temp_dir().join(format!("sm-journal-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let _ = std::fs::remove_file(path(&dir).unwrap());
        add_at(&dir, "cleanup", "", "10", None);
        add_at(&dir, "startup_off", "App", "", Some(Undo::Startup { id: "hkcu|App".into(), enabled: true }));
        let list = load(&dir).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].kind, "startup_off");
        assert_eq!(list[0].id, 2);
        for _ in 0..MAX_ENTRIES + 5 {
            add_at(&dir, "cleanup", "", "1", None);
        }
        assert_eq!(load(&dir).unwrap().len(), MAX_ENTRIES);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn moves_merge_into_one_row() {
        let dir = std::env::temp_dir().join(format!("sm-journal-moves-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let _ = std::fs::remove_file(path(&dir).unwrap());
        let mv = |n: &str| vec![(format!("C:/D/{n}"), format!("C:/D/Docs/{n}"))];
        sort_at(&dir, "C:/D", mv("a"), 3600, 10, |_, _| true).unwrap();
        add_at(&dir, "cleanup", "", "1", None);
        sort_at(&dir, "C:/D", mv("b"), 3600, 10, |_, _| true).unwrap();
        let list = load(&dir).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].kind, "autosort");
        assert_eq!(list[0].detail, "2");
        // Over the cap: a new row.
        sort_at(&dir, "C:/D", (0..10).flat_map(|i| mv(&i.to_string())).collect(), 3600, 10, |_, _| true).unwrap();
        assert_eq!(load(&dir).unwrap().len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_journal_prevents_moves_and_preserves_old_data() {
        let dir = std::env::temp_dir().join(format!("sm-corrupt-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = path(&dir).unwrap();
        std::fs::write(&file, b"broken").unwrap();
        let run = sort_at(&dir, "source", vec![("a".into(), "b".into())], 30, 8, |_, _| panic!("unlogged move"));
        assert!(run.is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"broken");
        std::fs::write(dir.join("foreign.txt"), b"keep").unwrap();
        remove_store_at(&dir);
        assert!(dir.join("foreign.txt").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn undo_roundtrips_as_json() {
        let u = Undo::Dns { adapters: vec![(12, "1.1.1.1,8.8.8.8".into()), (7, String::new())] };
        let s = serde_json::to_string(&u).unwrap();
        assert!(s.contains("\"type\":\"dns\""));
        assert_eq!(serde_json::from_str::<Undo>(&s).unwrap(), u);
    }
}
