use super::*;
use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{DesktopWallpaper, IDesktopWallpaper, DESKTOP_WALLPAPER_POSITION};

#[derive(Clone, Serialize)]
pub(super) struct Screen {
    pub id: String,
    pub width: i32,
    pub height: i32,
    pub left: i32,
    pub top: i32,
    primary: bool,
    #[serde(skip)]
    pub path: String,
}

struct Apartment(bool);
impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

pub(super) struct Desktop {
    api: IDesktopWallpaper,
    pub list: Vec<Screen>,
    position: DESKTOP_WALLPAPER_POSITION,
    // Release the COM object before balancing this thread's initialization.
    _apartment: Apartment,
}

fn string(ptr: PWSTR) -> String {
    if ptr.is_null() {
        return String::new();
    }
    unsafe {
        let s = ptr.to_string().unwrap_or_default();
        CoTaskMemFree(Some(ptr.0.cast()));
        s
    }
}

fn position(fit: &str) -> DESKTOP_WALLPAPER_POSITION {
    DESKTOP_WALLPAPER_POSITION(match fit {
        "center" => 0,
        "tile" => 1,
        "stretch" => 2,
        "fit" => 3,
        "span" => 5,
        _ => 4,
    })
}

fn error(e: windows::core::Error) -> String {
    format!(
        "{}: {e}",
        tr(
            "Не удалось получить доступ к фону Windows",
            "Windows wallpaper unavailable"
        )
    )
}

impl Desktop {
    pub fn open() -> Res<Self> {
        unsafe {
            // Tauri workers may already belong to a different COM apartment.
            let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            if hr != windows::Win32::Foundation::RPC_E_CHANGED_MODE {
                hr.ok().map_err(error)?;
            }
            let apartment = Apartment(hr.is_ok());
            let api: IDesktopWallpaper =
                CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL).map_err(error)?;
            let mut list = Vec::new();
            for i in 0..api.GetMonitorDevicePathCount().map_err(error)? {
                let id = string(api.GetMonitorDevicePathAt(i).map_err(error)?);
                if id.is_empty() {
                    continue;
                }
                let key = HSTRING::from(&id);
                let Ok(rect) = api.GetMonitorRECT(&key) else {
                    continue;
                };
                if rect.right <= rect.left || rect.bottom <= rect.top {
                    continue;
                }
                let path = string(api.GetWallpaper(&key).map_err(error)?);
                list.push(Screen {
                    id,
                    path,
                    primary: rect.left == 0 && rect.top == 0,
                    left: rect.left,
                    top: rect.top,
                    width: rect.right - rect.left,
                    height: rect.bottom - rect.top,
                });
            }
            list.sort_by_key(|s| !s.primary);
            let position = api.GetPosition().map_err(error)?;
            Ok(Self {
                api,
                list,
                position,
                _apartment: apartment,
            })
        }
    }

    pub fn set(&self, id: &str, path: &str) -> Res<()> {
        // An empty background still needs a non-null, terminated string.
        let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        let file = PCWSTR(wide.as_ptr());
        unsafe {
            if id.is_empty() {
                self.api.SetWallpaper(PCWSTR::null(), file)
            } else {
                self.api.SetWallpaper(&HSTRING::from(id), file)
            }
            .map_err(error)
        }
    }

    pub fn fit(&self, fit: &str) -> Res<()> {
        let pos = position(fit);
        if self.position != pos {
            unsafe {
                self.api.SetPosition(pos).map_err(error)?;
            }
        }
        Ok(())
    }

    pub fn rollback(&self, targets: &[&Screen]) -> Res<()> {
        unsafe {
            self.api.SetPosition(self.position).map_err(error)?;
        }
        for m in targets {
            self.set(&m.id, &m.path)?;
        }
        Ok(())
    }
}

pub(super) fn targets<'a>(list: &'a [Screen], id: &str) -> Res<Vec<&'a Screen>> {
    let picked: Vec<_> = list
        .iter()
        .filter(|m| id.is_empty() || m.id == id)
        .collect();
    if picked.is_empty() {
        return Err(tr(
            "Монитор отключён. Выберите другой.",
            "Monitor disconnected. Select another one.",
        ));
    }
    Ok(picked)
}

pub(super) fn multiple(s: &Saved) -> Res<Option<Desktop>> {
    let selected = !s.options.monitor.is_empty() || !s.screens.is_empty();
    match Desktop::open() {
        Ok(d) if d.list.len() > 1 || selected => Ok(Some(d)),
        Err(e) if selected => Err(e),
        _ => Ok(None),
    }
}

pub(super) fn managed(data: &Path, s: &Saved, m: &Screen) -> bool {
    is_ours(data, &m.path) || owns_solid(s, &m.path)
}

fn commit(
    data: &Path,
    s: &Saved,
    d: &Desktop,
    chosen: &[&Screen],
    action: impl FnOnce() -> Res<()>,
) -> Res<()> {
    let color = desktop_color();
    if let Err(err) = action().and_then(|_| save(data, s)) {
        if color != desktop_color() {
            set_color(color)?;
        }
        d.rollback(chosen)?;
        return Err(err);
    }
    *ROTATION_ERROR.lock() = None;
    sweep(data, s);
    Ok(())
}

pub(super) fn apply_to(
    data: &Path,
    s: &mut Saved,
    d: &Desktop,
    picture: Option<(&str, &Path)>,
    color: Option<u32>,
) -> Res<()> {
    let id = s.options.monitor.clone();
    let chosen = targets(&d.list, &id)?;
    if !id.is_empty() && color.is_some() {
        return Err(tr(
            "Для цвета выберите все мониторы",
            "Select all monitors to set a color",
        ));
    }
    let mut frames = Vec::new();
    if let Some((key, source)) = picture {
        if let Some(&crop) = key.strip_prefix("u:").and_then(|file| s.crops.get(file)) {
            if s.options.fit == "span" {
                let width = chosen.iter().map(|m| m.left + m.width).max().unwrap()
                    - chosen.iter().map(|m| m.left).min().unwrap();
                let height = chosen.iter().map(|m| m.top + m.height).max().unwrap()
                    - chosen.iter().map(|m| m.top).min().unwrap();
                frames.push((
                    "",
                    crop::rendered(data, source, crop, width as u32, height as u32)?,
                ));
            } else {
                for m in &chosen {
                    frames.push((
                        m.id.as_str(),
                        crop::rendered(data, source, crop, m.width as u32, m.height as u32)?,
                    ));
                }
            }
        }
    }
    let mut original = snapshot()?;
    if let Some(first) = s.screens.values().next() {
        original.style = first.style.clone();
        original.tile = first.tile.clone();
        original.color = first.color;
    }
    // Upgrades from the single-background version may have a single shared backup.
    if let Some(old) = &s.previous {
        for m in &d.list {
            if managed(data, s, m) {
                s.screens.entry(m.id.clone()).or_insert_with(|| old.clone());
            }
        }
    }
    for m in &chosen {
        if managed(data, s, m) && s.screens.contains_key(&m.id) {
            continue;
        }
        let old = Previous {
            path: m.path.clone(),
            ..original.clone()
        };
        s.screens.insert(m.id.clone(), backup(data, &old)?);
    }
    save(data, s)?;
    s.last_change = now();
    s.last_id = picture.map(|(key, _)| key.into());
    if color.is_some() {
        s.options.auto = false;
    }
    if id.is_empty() {
        s.solid = color;
    }
    commit(data, s, d, &chosen, || {
        if let Some((_, path)) = picture {
            d.fit(&s.options.fit)?;
            if frames.is_empty() {
                return d.set(&id, &path.to_string_lossy());
            }
            for (screen, frame) in &frames {
                d.set(screen, &frame.to_string_lossy())?;
            }
            Ok(())
        } else {
            if let Some(rgb) = color {
                set_color(rgb)?;
            }
            spi_set("")
        }
    })
}

pub(super) fn restore_on(
    data: &Path,
    s: &mut Saved,
    d: &Desktop,
    chosen: &[&Screen],
    uninstall: bool,
) -> Res<()> {
    let mut plan = Vec::new();
    for m in chosen {
        let mut old = s
            .screens
            .remove(&m.id)
            .or_else(|| s.previous.clone())
            .ok_or_else(|| tr("Прежние обои не найдены", "Previous wallpaper not found"))?;
        old.path = original_path(&old)?;
        if uninstall && is_ours(data, &old.path) {
            let dir = util::env_path("APPDATA")
                .ok_or_else(|| tr("Нет папки AppData", "Missing AppData"))?
                .join(r"Microsoft\Windows\Themes");
            old.path = preserve_background(Path::new(&old.path), &dir)?;
        }
        plan.push((&m.id, old));
    }
    let Some((_, original)) = plan.first() else {
        return Err(tr("Нечего возвращать", "Nothing to restore"));
    };
    let final_restore = s.screens.is_empty()
        && !d
            .list
            .iter()
            .any(|m| managed(data, s, m) && !chosen.iter().any(|n| n.id == m.id));
    if final_restore {
        s.previous = None;
        s.solid = None;
    }
    s.options.auto = false;
    s.last_id = None;
    commit(data, s, d, chosen, || {
        if final_restore {
            let fit = FITS.iter().find(|fit| {
                let (style, tile) = fit_values(fit);
                original.style.as_deref() == Some(style) && original.tile.as_deref() == Some(tile)
            });
            if let Some(fit) = fit {
                d.fit(fit)?;
            }
            if let Some(color) = original.color.filter(|&c| c != desktop_color()) {
                set_color(color)?;
            }
        }
        for (id, old) in &plan {
            d.set(id, &old.path)?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "reads the current Windows desktop without changing it"]
    fn connected_screens() {
        let d = Desktop::open().unwrap();
        assert!(!d.list.is_empty());
        for m in &d.list {
            println!(
                "{}x{} primary={} image={}",
                m.width,
                m.height,
                m.primary,
                !m.path.is_empty()
            );
            assert_eq!(targets(&d.list, &m.id).unwrap().len(), 1);
        }
    }

    #[test]
    fn legacy_settings_default_to_all_and_keep_restore_data() {
        let mut saved: Saved = serde_json::from_str(
            r#"{"options":{"auto":true,"fit":"center"},"previous":{"path":"before.jpg"}}"#,
        )
        .unwrap();
        assert!(saved.options.monitor.is_empty() && saved.options.auto);
        assert_eq!(saved.options.fit, "center");
        assert!(saved.screens.is_empty());
        saved.options.monitor = "second".into();
        saved.screens.insert(
            "second".into(),
            Previous {
                path: "other.jpg".into(),
                ..Default::default()
            },
        );
        let loaded: Saved = serde_json::from_slice(&serde_json::to_vec(&saved).unwrap()).unwrap();
        assert_eq!(loaded.options.monitor, "second");
        assert_eq!(loaded.previous.unwrap().path, "before.jpg");
        assert_eq!(loaded.screens["second"].path, "other.jpg");
    }

    #[test]
    fn disconnected_never_means_all() {
        let list: Vec<_> = ["right", "left"]
            .into_iter()
            .map(|id| Screen {
                id: id.into(),
                left: 0,
                top: 0,
                width: 800,
                height: 600,
                primary: id == "left",
                path: id.into(),
            })
            .collect();
        assert_eq!(targets(&list, "").unwrap().len(), 2);
        assert_eq!(targets(&list, "right").unwrap()[0].path, "right");
        assert!(targets(&list, "unknown").is_err());
    }
}
