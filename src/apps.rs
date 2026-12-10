//! Installed applications: freedesktop `.desktop` entries, their command
//! lines and their icons. The launcher panel of the window manager lists them.

use crate::canvas::Image;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Size of a Warp 4 desktop icon on a high-resolution display.
pub const ICON: i32 = 40;

pub struct App {
    /// Name of its desktop entry, lower case: what Wayland calls the app id.
    pub id: String,
    pub name: String,
    pub exec: String,
    pub terminal: bool,
    pub icon: String,
    pub wm_class: String,
    /// Lower-case text a search also looks in: generic name and keywords.
    pub extra: String,
}

fn data_dirs() -> Vec<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into()));
    let mut dirs = vec![std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or(home.join(".local/share"))];
    let sys = std::env::var("XDG_DATA_DIRS").unwrap_or_default();
    let sys = if sys.is_empty() { "/usr/local/share:/usr/share".to_string() } else { sys };
    dirs.extend(sys.split(':').filter(|s| !s.is_empty()).map(PathBuf::from));
    dirs
}

pub fn parse_desktop(text: &str) -> Option<App> {
    let mut app =
        App { id: String::new(), name: String::new(), exec: String::new(), terminal: false, icon: String::new(), wm_class: String::new(), extra: String::new() };
    let mut in_entry = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        if !in_entry {
            continue;
        }
        let v = v.trim();
        match k.trim() {
            "Type" if v != "Application" => return None,
            "NoDisplay" | "Hidden" if v == "true" => return None,
            "Name" => app.name = v.to_string(),
            "Exec" => app.exec = v.to_string(),
            "Icon" => app.icon = v.to_string(),
            "StartupWMClass" => app.wm_class = v.to_string(),
            "Terminal" => app.terminal = v == "true",
            "GenericName" | "Keywords" | "Categories" => {
                app.extra.push_str(&v.to_lowercase().replace(';', " "));
                app.extra.push(' ');
            }
            _ => {}
        }
    }
    (!app.name.is_empty() && !app.exec.is_empty()).then_some(app)
}

pub fn load_apps() -> Vec<App> {
    let mut seen = HashSet::new();
    let mut apps = Vec::new();
    for dir in data_dirs() {
        let Ok(rd) = std::fs::read_dir(dir.join("applications")) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            // An entry in an earlier directory overrides later ones, even
            // when it only says "hidden".
            if !name.ends_with(".desktop") || !seen.insert(name.clone()) {
                continue;
            }
            if let Some(mut app) = std::fs::read_to_string(e.path()).ok().and_then(|t| parse_desktop(&t)) {
                app.id = name.trim_end_matches(".desktop").to_lowercase();
                apps.push(app);
            }
        }
    }
    apps.sort_by_key(|a| a.name.to_lowercase());
    apps
}

/// The command line of an Exec key, without its `%f`-style field codes.
pub fn command_line(exec: &str) -> String {
    exec.split_whitespace()
        .filter(|t| !(t.len() == 2 && t.starts_with('%') && *t != "%%"))
        .map(|t| t.replace("%%", "%"))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn program(exec: &str) -> String {
    let first = exec.split_whitespace().find(|t| !t.contains('=') && *t != "env").unwrap_or("");
    first.rsplit('/').next().unwrap_or(first).to_string()
}

/// How well an application answers a search, lower being better; `None`
/// when it does not. An empty search matches everything.
pub fn rank(app: &App, query: &str) -> Option<u32> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Some(0);
    }
    let name = app.name.to_lowercase();
    if name.starts_with(&q) {
        Some(0)
    } else if name.split(|c: char| !c.is_alphanumeric()).any(|w| w.starts_with(&q)) {
        Some(1)
    } else if name.contains(&q) {
        Some(2)
    } else if program(&app.exec).to_lowercase().contains(&q) {
        Some(3)
    } else if app.extra.split_whitespace().any(|w| w.starts_with(&q)) {
        Some(4)
    } else {
        None
    }
}

pub fn load_png(path: &Path) -> Option<Image> {
    let mut dec = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).ok()?));
    dec.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = dec.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let n = match info.color_type {
        png::ColorType::Rgba => 4,
        png::ColorType::Rgb => 3,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Grayscale => 1,
        png::ColorType::Indexed => return None,
    };
    let mut img = Image::new(info.width as i32, info.height as i32, 0);
    for (i, p) in buf[..info.buffer_size()].chunks_exact(n).enumerate() {
        let (r, g, b, a) = match n {
            4 => (p[0], p[1], p[2], p[3]),
            3 => (p[0], p[1], p[2], 255),
            2 => (p[0], p[0], p[0], p[1]),
            _ => (p[0], p[0], p[0], 255),
        };
        let pm = |c: u8| (c as u32 * a as u32 + 127) / 255;
        img.px[i] = (a as u32) << 24 | pm(r) << 16 | pm(g) << 8 | pm(b);
    }
    Some(img)
}

/// A program's own icon from the installed icon themes, as a tile-sized image.
pub fn theme_icon(name: &str) -> Option<Image> {
    if name.is_empty() {
        return None;
    }
    let mut candidates = Vec::new();
    if name.starts_with('/') {
        candidates.push(PathBuf::from(name));
    } else {
        for dir in data_dirs() {
            for size in ["48x48", "64x64", "96x96", "128x128", "256x256", "32x32", "512x512"] {
                candidates.push(dir.join(format!("icons/hicolor/{size}/apps/{name}.png")));
            }
            candidates.push(dir.join(format!("pixmaps/{name}.png")));
        }
    }
    let img = candidates.iter().find(|p| p.extension().is_some_and(|e| e == "png") && p.is_file()).and_then(|p| load_png(p))?;
    Some(if (img.w, img.h) == (ICON, ICON) { img } else { img.scaled(ICON, ICON) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_entries() {
        let app = parse_desktop("[Desktop Entry]\nType=Application\nName=Files\nExec=nautilus --new-window %U\nKeywords=folder;manager;\n[Desktop Action x]\nName=Other\n").unwrap();
        assert_eq!(app.name, "Files");
        assert_eq!(command_line(&app.exec), "nautilus --new-window");
        assert_eq!(program("env FOO=1 /usr/bin/gimp-3.0 %U"), "gimp-3.0");
        assert!(parse_desktop("[Desktop Entry]\nName=x\nExec=x\nNoDisplay=true\n").is_none());
        assert_eq!(rank(&app, "fi"), Some(0));
        assert_eq!(rank(&app, "ile"), Some(2));
        assert_eq!(rank(&app, "naut"), Some(3));
        assert_eq!(rank(&app, "fold"), Some(4));
        assert_eq!(rank(&app, "zzz"), None);
    }
}
