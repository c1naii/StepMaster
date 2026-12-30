use super::*;
use image::{imageops, RgbImage};

/// Position is a fraction of the available travel on each axis, independent of resolution.
#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq)]
pub struct Crop {
    zoom: f64,
    x: f64,
    y: f64,
}

impl Crop {
    fn validate(self) -> Res<()> {
        if !(0.25..=5.0).contains(&self.zoom)
            || !(0.0..=1.0).contains(&self.x)
            || !(0.0..=1.0).contains(&self.y)
        {
            return Err(tr("Неверные параметры кадра", "Invalid crop"));
        }
        Ok(())
    }

    fn render(self, source: &Path, w: u32, h: u32) -> Res<RgbImage> {
        self.validate()?;
        if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 64_000_000 {
            return Err(tr("Неверный размер экрана", "Invalid screen size"));
        }
        let img = image::open(source).map_err(|e| e.to_string())?;
        let (iw, ih) = (img.width(), img.height());
        let scale = (w as f64 / iw as f64).max(h as f64 / ih as f64) * self.zoom;
        // Clip before resizing so 500% zoom never allocates a five-screen image.
        let axis = |src: u32, dst: u32, pos: f64| {
            let len = ((dst as f64 / scale).round() as u32).clamp(1, src);
            let start = ((src - len) as f64 * pos).round() as u32;
            let out = ((src as f64 * scale).round() as u32).clamp(1, dst);
            (start, len, out, ((dst - out) as f64 * pos).round() as i64)
        };
        let (x, cw, ow, dx) = axis(iw, w, self.x);
        let (y, ch, oh, dy) = axis(ih, h, self.y);
        let clipped = img.crop_imm(x, y, cw, ch).to_rgba8();
        let resized = imageops::resize(&clipped, ow, oh, imageops::FilterType::CatmullRom);
        let mut out = RgbImage::new(w, h);
        for (px, py, p) in resized.enumerate_pixels() {
            let [r, g, b, a] = p.0;
            let blend = |v: u8| ((v as u16 * a as u16 + 127) / 255) as u8;
            out.put_pixel(
                px + dx as u32,
                py + dy as u32,
                image::Rgb([blend(r), blend(g), blend(b)]),
            );
        }
        Ok(out)
    }
}

fn prefix(source: &Path) -> String {
    format!(
        "{}.",
        source.file_name().unwrap_or_default().to_string_lossy()
    )
}

// Windows reports the rendered file. Keep the library identity for rotation and deletion.
pub(super) fn matches(data: &Path, source: &Path, active: &str) -> bool {
    if same_path(&source.to_string_lossy(), active) {
        return true;
    }
    let p = Path::new(active);
    p.parent().is_some_and(|dir| {
        same_path(
            &dir.to_string_lossy(),
            &root(data).join("crops").to_string_lossy(),
        )
    }) && p
        .file_name()
        .is_some_and(|file| file.to_string_lossy().starts_with(&prefix(source)))
}

fn key(c: Crop) -> String {
    // Quantize for stable identities across JSON round trips.
    format!("{:.6}-{:.6}-{:.6}", c.zoom, c.x, c.y)
}

pub(super) fn current(data: &Path, source: &Path, s: &Saved, active: &str) -> bool {
    let Some(c) = source
        .file_name()
        .and_then(|f| f.to_str())
        .and_then(|f| s.crops.get(f))
    else {
        return same_path(&source.to_string_lossy(), active);
    };
    matches(data, source, active)
        && Path::new(active).file_name().is_some_and(|f| {
            f.to_string_lossy()
                .starts_with(&format!("{}{}-", prefix(source), key(*c)))
        })
}

pub(super) fn rendered(data: &Path, source: &Path, crop: Crop, w: u32, h: u32) -> Res<PathBuf> {
    crop.validate()?;
    let dir = root(data).join("crops");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    if dir.ancestors().any(crate::fsops::is_reparse_path) {
        return Err(tr("Недоступна папка обоев", "Wallpaper folder unavailable"));
    }
    let key = key(crop);
    let path = dir.join(format!("{}{}-{w}x{h}.png", prefix(source), key));
    if path.is_file() && !crate::fsops::is_reparse_path(&path) {
        return Ok(path);
    }
    let pixels = crop.render(source, w, h)?;
    let tmp = dir.join(format!("{}.tmp", seed()));
    let mut file = fs::File::create_new(&tmp).map_err(|e| e.to_string())?;
    let result = image::ImageEncoder::write_image(
        image::codecs::png::PngEncoder::new(&mut file),
        pixels.as_raw(),
        w,
        h,
        image::ExtendedColorType::Rgb8,
    )
    .map_err(|e| e.to_string());
    drop(file);
    if let Err(e) = result.and_then(|_| fs::rename(&tmp, &path).map_err(|e| e.to_string())) {
        let _ = fs::remove_file(tmp);
        return Err(e);
    }
    Ok(path)
}

pub(super) fn update(s: &mut Saved, id: &str, next: Option<Crop>) -> Res<()> {
    let file = id
        .strip_prefix("u:")
        .filter(|name| valid_file(name))
        .ok_or_else(|| tr("Выберите свои обои", "Choose a personal wallpaper"))?;
    if let Some(c) = next {
        c.validate()?;
        s.crops.insert(file.to_owned(), c);
    } else {
        s.crops.remove(file);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_personal_images_allow_valid_crops() {
        let mut s = Saved::default();
        let c = Crop {
            zoom: 2.0,
            x: 0.75,
            y: 0.25,
        };
        for id in ["b:snow", "u:../x.jpg", "u:", "x:123"] {
            assert!(update(&mut s, id, Some(c)).is_err());
        }
        for bad in [
            Crop { zoom: 0., ..c },
            Crop { x: 1.1, ..c },
            Crop { y: f64::NAN, ..c },
        ] {
            assert!(update(&mut s, "u:a.jpg", Some(bad)).is_err());
        }
        update(&mut s, "u:a.jpg", Some(c)).unwrap();
        let mut s: Saved = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
        assert_eq!(s.crops["a.jpg"], c);
        update(&mut s, "u:a.jpg", None).unwrap();
        assert!(s.crops.is_empty());
    }

    #[test]
    fn render_keeps_original_and_respects_position() {
        let dir = std::env::temp_dir().join(format!("sm-crop-{}", seed()));
        fs::create_dir_all(lib_dir(&dir)).unwrap();
        let p = lib_dir(&dir).join("sample.png");
        RgbImage::from_fn(80, 40, |x, y| image::Rgb([x as u8, y as u8, 200]))
            .save(&p)
            .unwrap();
        let bytes = fs::read(&p).unwrap();
        let c = Crop {
            zoom: 2.,
            x: 1.,
            y: 1.,
        };
        let out = rendered(&dir, &p, c, 40, 40).unwrap();
        assert!(matches(&dir, &p, &out.to_string_lossy()));
        assert!(!matches(
            &dir,
            &lib_dir(&dir).join("other.png"),
            &out.to_string_lossy()
        ));
        let mut s = Saved::default();
        assert!(!current(&dir, &p, &s, &out.to_string_lossy()));
        update(&mut s, "u:sample.png", Some(c)).unwrap();
        assert!(current(&dir, &p, &s, &out.to_string_lossy()));
        assert!(!current(&dir, &p, &s, &p.to_string_lossy()));
        assert_eq!(dims(&out), (40, 40));
        let first = image::open(&out).unwrap().to_rgb8().get_pixel(0, 0).0;
        assert!(first[0] >= 59 && first[1] >= 19);
        let wide = rendered(&dir, &p, c, 64, 36).unwrap();
        assert_ne!(out, wide);
        assert_eq!(dims(&wide), (64, 36));
        let small = Crop {
            zoom: 0.5,
            x: 0.5,
            y: 0.5,
        }
        .render(&p, 80, 40)
        .unwrap();
        assert_eq!(small.get_pixel(0, 0).0, [0; 3]);
        assert_eq!(small.get_pixel(40, 20).0[2], 200);
        assert_eq!(fs::read(p).unwrap(), bytes);
        fs::remove_dir_all(dir).unwrap();
    }
}
