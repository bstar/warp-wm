//! Paths and the line-based configuration file.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

/// A program object: an icon on the desktop or in the WarpCenter tray.
#[derive(Clone, Debug)]
pub struct Object {
    /// Icon name (looked up among the imported originals) or a path to a PNG.
    pub icon: String,
    pub title: String,
    /// WM_CLASS names (instance or class, case-insensitive) of its windows:
    /// the icon is drawn "in use" while one is open.
    pub classes: Vec<String>,
    /// A command line, or `@programs`, `@windows`, `@shutdown`.
    pub command: String,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum CommandKey {
    Alt,
    Super,
    None,
}

pub struct Config {
    pub background: u32,
    pub command_key: CommandKey,
    /// Alt+F4, Ctrl+Esc and the other Presentation Manager keys.
    pub pm_keys: bool,
    /// Draw text antialiased, from the outline fonts in the data directory.
    pub smooth_fonts: bool,
    /// The em of that text, in pixels.
    pub font_size: f32,
    pub warpcenter: bool,
    /// Font announced to toolkit applications (GTK, Chromium) over XSETTINGS.
    pub app_font: Option<String>,
    /// Keep the outer desktop's portal away from programs in this session.
    pub hide_portal: bool,
    /// The desktop's bitmap: the name of an imported background or a path
    /// to a PNG.
    pub wallpaper: Option<String>,
    pub objects: Vec<Object>,
    pub tray: Vec<Object>,
    /// WM_CLASS -> icon name, for programs that have no object.
    pub icons: Vec<(String, String)>,
}

fn home() -> PathBuf {
    PathBuf::from(env::var_os("HOME").unwrap_or_else(|| "/".into()))
}

pub fn data_dir() -> PathBuf {
    if let Some(d) = env::var_os("WARPWM_DATA") {
        return d.into();
    }
    match env::var_os("XDG_DATA_HOME") {
        Some(d) if !d.is_empty() => PathBuf::from(d).join("warpwm"),
        _ => home().join(".local/share/warpwm"),
    }
}

pub fn config_path() -> PathBuf {
    if let Some(p) = env::var_os("WARPWM_CONFIG") {
        return p.into();
    }
    match env::var_os("XDG_CONFIG_HOME") {
        Some(d) if !d.is_empty() => PathBuf::from(d).join("warpwm/config"),
        _ => home().join(".config/warpwm/config"),
    }
}

pub fn on_path(prog: &str) -> bool {
    env::var_os("PATH")
        .map(|p| env::split_paths(&p).any(|d| d.join(prog).is_file()))
        .unwrap_or(false)
}

const TERMINALS: &[(&str, &str)] = &[
    ("alacritty", "Alacritty"),
    ("kitty", "kitty"),
    ("ghostty", "ghostty,com.mitchellh.ghostty"),
    ("xterm", "XTerm"),
];
const GUI_EDITORS: &[(&str, &str)] = &[
    ("gnome-text-editor", "gnome-text-editor,org.gnome.TextEditor"),
    ("gedit", "gedit"),
    ("mousepad", "Mousepad"),
    ("kate", "kate"),
    ("gvim", "Gvim"),
];
const TERMINAL_EDITORS: &[&str] = &["nvim", "vim", "micro", "nano", "vi"];
const BROWSERS: &[(&str, &str)] = &[
    ("firefox", "firefox,Navigator"),
    ("chromium --ozone-platform=x11", "Chromium,chromium-browser"),
    ("google-chrome-stable --ozone-platform=x11", "Google-chrome"),
    ("brave --ozone-platform=x11", "Brave-browser"),
];
const FILE_MANAGERS: &[&str] = &["nautilus", "thunar", "dolphin", "pcmanfm", "nemo"];

fn first(list: &[(&'static str, &'static str)]) -> Option<(&'static str, &'static str)> {
    // Entries are command lines; the program is the first word.
    list.iter().copied().find(|(cmd, _)| on_path(cmd.split(' ').next().unwrap_or(cmd)))
}

/// Command that runs `cmd` in a terminal window whose WM_CLASS is `class`,
/// so its object can tell it apart from ordinary terminal windows.
fn in_terminal(term: &str, class: &str, cmd: &str) -> Option<String> {
    match term {
        "kitty" => Some(format!("kitty --class {class} {cmd}")),
        "alacritty" => Some(format!("alacritty --class {class},{class} -e {cmd}")),
        "xterm" => Some(format!("xterm -class {class} -name {class} -e {cmd}")),
        _ => None,
    }
}

/// `cmd` wrapped so that it runs in the first installed terminal emulator.
pub fn in_default_terminal(cmd: &str) -> Option<String> {
    let (term, _) = first(TERMINALS)?;
    Some(if term == "kitty" { format!("kitty {cmd}") } else { format!("{term} -e {cmd}") })
}

/// The objects of a fresh Warp 4 desktop that have a counterpart here, each
/// pointed at the closest Linux program installed on this machine:
/// (keyword, icon, title, classes and command).
fn default_objects() -> Vec<(&'static str, &'static str, &'static str, Option<(String, String)>)> {
    let term = first(TERMINALS);
    let tedit = TERMINAL_EDITORS.iter().copied().find(|e| on_path(e));
    let wrapped = |class: &str, arg: &str| {
        let cmd = format!("{}{}", tedit?, arg);
        in_terminal(term?.0, class, &cmd).map(|c| (class.to_string(), c))
    };
    let plain = |hit: Option<(&str, &str)>| hit.map(|(prog, classes)| (classes.to_string(), prog.to_string()));
    let own = |cmd: &str| Some((String::new(), cmd.to_string()));
    let config = config_path();
    vec![
        ("object", "System", "OS/2 System", wrapped("System", &format!(" {}", config.display()))),
        ("object", "Folder", "Programs", own("@programs")),
        ("object", "OS2Window", "OS/2 Window", plain(term)),
        ("object", "DataFile", "OS/2 System Editor", plain(first(GUI_EDITORS)).or_else(|| wrapped("Editor", ""))),
        ("object", "Connections", "WebExplorer", plain(first(BROWSERS))),
        ("object", "Drives", "Drives", FILE_MANAGERS.iter().find(|f| on_path(f)).map(|f| (String::new(), f.to_string()))),
        ("object", "WindowList", "Window List", own("@windows")),
        ("object", "Shredder", "Shredder", own("@shredder")),
        ("tray", "OS2Window", "OS/2 Window", plain(term)),
        ("tray", "Connections", "WebExplorer", plain(first(BROWSERS))),
        ("tray", "Drives", "Drives", FILE_MANAGERS.iter().find(|f| on_path(f)).map(|f| (String::new(), f.to_string()))),
    ]
}

fn default_text() -> String {
    let mut s = String::from(
        "# warpwm configuration\n\
         #\n\
         # background  = #RRGGBB     desktop colour\n\
         # wallpaper   = NAME|PATH|none   the desktop's bitmap: an imported background\n\
         #                           (see `warpwm icons`) or a PNG, stretched to the screen\n\
         # command_key = alt|super|none   modifier for Space (programs), Home (full screen),\n\
         #                           and for moving (left button) and sizing (right button) a window from anywhere\n\
         # pm_keys     = true|false  Alt+F4 close, Ctrl+Esc window list, Alt+Esc next window,\n\
         #                           Alt+F5 restore, Alt+F9 minimize, Alt+F10 maximize, Alt+F11 hide\n\
         # warpcenter  = true|false  the WarpCenter bar along the top\n\
         # smooth_fonts = true|false antialiased text from fonts/WorkplaceSans.ttf and\n\
         #                           fonts/WorkplaceSans-Bold.ttf in the data directory (see the README)\n\
         # font_size   = PIXELS      the em of that text; 15 matches WarpSans\n\
         # app_font    = FAMILY SIZE menu and dialog font given to GTK and Chromium programs\n\
         # hide_portal = true|false  hide the outer desktop's portal, so file dialogs open in here\n\
         #\n\
         # object ICON | TITLE | WM_CLASS[,WM_CLASS...] | COMMAND\n\
         #     An object on the desktop, placed down the left edge in this order.\n\
         #     ICON names an imported original (see `warpwm icons`) or is a path\n\
         #     to a PNG. COMMAND is a command line, or one of\n\
         #     @programs (the list of installed programs), @windows (the Window\n\
         #     List), @shutdown.\n\
         # tray ICON | TITLE | WM_CLASS[,WM_CLASS...] | COMMAND\n\
         #     The same, as a small icon in the WarpCenter tray.\n\
         # icon WM_CLASS = ICON\n\
         #     Original icon to use for a program that has no object.\n\
         \n\
         background = #1C3F6E\n\
         wallpaper = dtopbgnd\n\
         command_key = alt\n\
         pm_keys = true\n\
         smooth_fonts = false\n\
         warpcenter = true\n\n",
    );
    for (kind, icon, title, target) in default_objects() {
        match target {
            Some((classes, cmd)) => s.push_str(&format!("{kind} {icon} | {title} | {classes} | {cmd}\n")),
            None => s.push_str(&format!("# {kind} {icon} | {title} | WM_CLASS | command\n")),
        }
    }
    s
}

fn parse_color(v: &str) -> Option<u32> {
    let h = v.trim().trim_start_matches('#');
    if h.len() != 6 {
        return None;
    }
    u32::from_str_radix(h, 16).ok().map(|c| 0xFF00_0000 | c)
}

fn parse_object(rest: &str) -> Option<Object> {
    let f: Vec<&str> = rest.splitn(4, '|').map(str::trim).collect();
    if f.len() != 4 || f[0].is_empty() || f[3].is_empty() {
        return None;
    }
    let mut classes: Vec<String> = f[2].split(',').map(|c| c.trim().to_lowercase()).filter(|c| !c.is_empty()).collect();
    if classes.is_empty() && !f[3].starts_with('@') {
        let prog = f[3].split_whitespace().next().unwrap_or("");
        classes.push(prog.rsplit('/').next().unwrap_or(prog).to_lowercase());
    }
    let title = if f[1].is_empty() { f[0] } else { f[1] };
    Some(Object { icon: f[0].to_string(), title: title.to_string(), classes, command: f[3].to_string() })
}

pub fn parse(text: &str) -> Config {
    let mut cfg = Config {
        background: 0xFF1C_3F6E,
        command_key: CommandKey::Alt,
        pm_keys: true,
        smooth_fonts: false,
        font_size: 15.0,
        warpcenter: true,
        app_font: None,
        hide_portal: true,
        wallpaper: Some("dtopbgnd".to_string()),
        objects: Vec::new(),
        tray: Vec::new(),
        icons: Vec::new(),
    };
    let flag = |v: &str, to: &mut bool| {
        *to = v == "true";
        v == "true" || v == "false"
    };
    for (n, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("object ") {
            if let Some(o) = parse_object(rest) {
                cfg.objects.push(o);
                continue;
            }
        } else if let Some(rest) = line.strip_prefix("tray ") {
            if let Some(o) = parse_object(rest) {
                cfg.tray.push(o);
                continue;
            }
        } else if let Some(rest) = line.strip_prefix("icon ") {
            if let Some((k, v)) = rest.split_once('=') {
                cfg.icons.push((k.trim().to_lowercase(), v.trim().to_string()));
                continue;
            }
        } else if let Some((k, v)) = line.split_once('=') {
            let v = v.trim();
            let ok = match k.trim() {
                "background" => parse_color(v).map(|c| cfg.background = c).is_some(),
                "command_key" => match v {
                    "alt" => Some(CommandKey::Alt),
                    "super" => Some(CommandKey::Super),
                    "none" => Some(CommandKey::None),
                    _ => None,
                }
                .map(|k| cfg.command_key = k)
                .is_some(),
                "pm_keys" => flag(v, &mut cfg.pm_keys),
                "smooth_fonts" => flag(v, &mut cfg.smooth_fonts),
                "font_size" => v.parse::<f32>().ok().filter(|s| (8.0..=40.0).contains(s)).map(|s| cfg.font_size = s).is_some(),
                "warpcenter" => flag(v, &mut cfg.warpcenter),
                "wallpaper" => {
                    cfg.wallpaper = (!v.is_empty() && v != "none").then(|| v.to_string());
                    true
                }
                "hide_portal" => flag(v, &mut cfg.hide_portal),
                "app_font" => {
                    cfg.app_font = (!v.is_empty()).then(|| v.to_string());
                    true
                }
                _ => false,
            };
            if ok {
                continue;
            }
        }
        eprintln!("warpwm: config line {} ignored: {}", n + 1, raw);
    }
    cfg
}

/// Load the config, writing a commented default on first run.
pub fn load() -> Config {
    let path = config_path();
    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(_) => {
            let t = default_text();
            if let Some(dir) = path.parent() {
                let _ = fs::create_dir_all(dir);
            }
            if fs::write(&path, &t).is_ok() {
                eprintln!("warpwm: wrote default config to {}", path.display());
            }
            t
        }
    };
    parse(&text)
}

/// Resolve an icon name to a file among the imported originals.
pub fn icon_path(data: &Path, name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        let p = PathBuf::from(name);
        return p.is_file().then_some(p);
    }
    let p = data.join("icons").join(format!("{}.png", name.trim_end_matches(".png")));
    p.is_file().then_some(p)
}

/// Resolve the desktop's bitmap: an imported background or a PNG.
pub fn wallpaper_path(data: &Path, name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        let p = PathBuf::from(name);
        return p.is_file().then_some(p);
    }
    let p = data.join("backgrounds").join(format!("{}.png", name.trim_end_matches(".png").to_lowercase()));
    p.is_file().then_some(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_objects_and_settings() {
        let c = parse(
            "background = #102030\ncommand_key = super\nwarpcenter = false\n\
             wallpaper = none\n\
             object Window | OS/2 Window | XTerm, Alacritty | alacritty -e sh\n\
             tray Editor | | | /usr/bin/gedit --new\nobject Programs | Programs | | @programs\nicon Firefox = Web\n",
        );
        assert_eq!(c.background, 0xFF10_2030);
        assert_eq!(c.command_key, CommandKey::Super);
        assert!(!c.warpcenter && c.pm_keys && c.wallpaper.is_none());
        assert_eq!(c.objects.len(), 2);
        assert_eq!(c.objects[0].classes, vec!["xterm", "alacritty"]);
        assert_eq!(c.objects[0].command, "alacritty -e sh");
        assert!(c.objects[1].classes.is_empty());
        assert_eq!((c.tray[0].title.as_str(), c.tray[0].classes[0].as_str()), ("Editor", "gedit"));
        assert_eq!(c.icons, vec![("firefox".to_string(), "Web".to_string())]);
    }
}
