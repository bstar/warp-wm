//! The window manager: reparenting frames with Presentation Manager's
//! sizing border, title bar, system menu and buttons; the WarpCenter; the
//! objects on the desktop; the Window List and the pop-up menus.

use crate::apps::{self, App, ICON};
use crate::bdf::Font;
use crate::canvas::{Image, BLACK, GREY, SHADOW, WHITE};
use crate::config::{self, CommandKey, Config, Object};
use std::collections::HashMap;
use std::error::Error;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::*;
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{CURRENT_TIME, NONE};

type Res<T> = Result<T, Box<dyn Error>>;

x11rb::atom_manager! {
    pub Atoms: AtomsCookie {
        WM_PROTOCOLS, WM_DELETE_WINDOW, WM_TAKE_FOCUS, WM_STATE, WM_CHANGE_STATE,
        UTF8_STRING,
        _NET_SUPPORTED, _NET_SUPPORTING_WM_CHECK, _NET_WM_NAME, _NET_ACTIVE_WINDOW,
        _NET_CLIENT_LIST, _NET_CLOSE_WINDOW, _NET_FRAME_EXTENTS, _NET_WM_ICON,
        _NET_WM_STATE, _NET_WM_STATE_FULLSCREEN, _NET_WM_STATE_HIDDEN,
        _NET_WM_STATE_MAXIMIZED_VERT, _NET_WM_STATE_MAXIMIZED_HORZ,
        _NET_WM_WINDOW_TYPE, _NET_WM_WINDOW_TYPE_NORMAL, _NET_WM_WINDOW_TYPE_DIALOG,
        _NET_WM_WINDOW_TYPE_UTILITY, _NET_WM_WINDOW_TYPE_DOCK, _NET_WM_WINDOW_TYPE_DESKTOP,
        _NET_WM_WINDOW_TYPE_SPLASH, _NET_WM_WINDOW_TYPE_NOTIFICATION,
        _NET_WM_WINDOW_TYPE_TOOLTIP, _NET_WM_WINDOW_TYPE_MENU,
        _NET_WM_WINDOW_TYPE_DROPDOWN_MENU, _NET_WM_WINDOW_TYPE_POPUP_MENU,
        _NET_WM_WINDOW_TYPE_COMBO, _NET_WM_WINDOW_TYPE_DND,
        MANAGER, _XSETTINGS_S0, _XSETTINGS_SETTINGS, _WARPWM_RESTART,
    }
}

// The Warp 4 colour scheme.
/// Title bar of the active window, and its text.
const TITLE_ACTIVE: u32 = 0xFF28_00AA;
const TITLE_ACTIVE_TEXT: u32 = WHITE;
const TITLE_INACTIVE: u32 = SHADOW;
const TITLE_INACTIVE_TEXT: u32 = GREY;
/// Selected list rows and icons, and the chosen item of a menu.
const HILITE: u32 = SHADOW;
const HILITE_TEXT: u32 = WHITE;
const MENU_HILITE: u32 = TITLE_ACTIVE;
/// What the titles of the desktop's icons stand on, over a bitmap.
const ICON_TEXT_BG: u32 = TITLE_ACTIVE;

// Frame metrics, in pixels.
/// Width of the sizing border on the left and right. The top and bottom
/// are a pixel deeper, as in Warp 4.
const BX: i32 = 4;
const BY: i32 = 5;
/// Height of the title bar, and the side of its square buttons.
const TH: i32 = 22;
/// How far from a corner the border sizes in both directions.
const CORNER: i32 = BY + TH;
/// Side of the small icon: the system menu's, the WarpCenter's.
const MINI: i32 = 20;
/// Height of the WarpCenter.
const WC_H: i32 = 26;
/// Width of a WarpCenter icon button.
const WC_BTN: i32 = WC_H + 1;
/// The cell of an object on the desktop: its icon over two lines of title.
const CELL_W: i32 = 104;
const CELL_H: i32 = ICON + 48;
const DOUBLE_CLICK_MS: u32 = 400;
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(20);
const LIST_W: i32 = 300;
const LIST_ROW: i32 = 24;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Btn {
    Min,
    Max,
    Close,
}

#[derive(Default, Clone, Copy)]
struct SizeHints {
    min: (i32, i32),
    max: (i32, i32),
    inc: (i32, i32),
    base: (i32, i32),
    user_pos: bool,
}

struct Client {
    win: Window,
    frame: Window,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    title: String,
    class: String,
    instance: String,
    transient_for: Option<Window>,
    /// A dialog: no minimize or maximize button.
    panel: bool,
    hints: SizeHints,
    wm_delete: bool,
    wm_take_focus: bool,
    accepts_input: bool,
    decorated: bool,
    fullscreen: bool,
    /// Fullscreen because it made itself the size of the screen, not
    /// because it asked to be: games and old programs do.
    implied: bool,
    maximized: bool,
    /// Geometry to go back to from fullscreen and from maximized.
    saved: (i32, i32, i32, i32),
    saved_max: (i32, i32, i32, i32),
    mini: bool,
    net_icon: Option<Image>,
    /// The icon of its system menu.
    icon: Image,
    pressed: Option<Btn>,
    /// Which way the border under the pointer sizes, for the pointer shape.
    zone: (i32, i32),
}

impl Client {
    fn deco(&self) -> bool {
        self.decorated && !self.fullscreen
    }
    fn resizable(&self) -> bool {
        let h = &self.hints;
        !(h.max.0 > 0 && h.max.1 > 0 && h.min == h.max)
    }
    fn top(&self) -> i32 {
        if self.deco() { BY + TH } else { 0 }
    }
    fn left(&self) -> i32 {
        if self.deco() { BX } else { 0 }
    }
    fn bottom(&self) -> i32 {
        if self.deco() { BY } else { 0 }
    }
    fn fw(&self) -> i32 {
        self.w + 2 * self.left()
    }
    fn fh(&self) -> i32 {
        self.h + self.top() + self.bottom()
    }
    fn visible(&self) -> bool {
        !self.mini
    }
    /// The buttons of its title bar, left to right.
    fn buttons(&self) -> &'static [Btn] {
        if self.panel {
            &[Btn::Close]
        } else if self.resizable() {
            &[Btn::Close, Btn::Min, Btn::Max]
        } else {
            &[Btn::Close, Btn::Min]
        }
    }
    /// Where a title bar button is, in frame coordinates.
    fn button_x(&self, b: Btn) -> Option<i32> {
        let all = self.buttons();
        let k = all.iter().position(|x| *x == b)?;
        Some(self.fw() - BX - (all.len() - k) as i32 * TH)
    }
    /// Which way a press at a frame position sizes the window: (0, 0) when
    /// it is not on the sizing border.
    fn border_at(&self, ex: i32, ey: i32) -> (i32, i32) {
        if !self.deco() || !self.resizable() || self.maximized {
            return (0, 0);
        }
        let (fw, fh) = (self.fw(), self.fh());
        if ex >= BX && ex < fw - BX && ey >= BY && ey < fh - BY {
            return (0, 0);
        }
        let dx = if ex < CORNER { -1 } else if ex >= fw - CORNER { 1 } else { 0 };
        let dy = if ey < CORNER { -1 } else if ey >= fh - CORNER { 1 } else { 0 };
        if ey < BY || ey >= fh - BY {
            (dx, if ey < BY { -1 } else { 1 })
        } else {
            (if ex < BX { -1 } else { 1 }, dy)
        }
    }
    /// Keep the frame no taller than the room there is, so the title bar
    /// and the bottom border can both be on screen at once.
    fn fit_height(&mut self, room: i32) {
        if !self.decorated || self.fullscreen || self.maximized {
            return;
        }
        let cap = room - (self.fh() - self.h);
        if self.h > cap && cap > 0 {
            self.h = self.constrain(self.w, cap).1;
        }
    }
    /// Constrain a client size to the WM_NORMAL_HINTS.
    fn constrain(&self, w: i32, h: i32) -> (i32, i32) {
        let hn = &self.hints;
        let (mut w, mut h) = (w.max(hn.min.0).max(1), h.max(hn.min.1).max(1));
        if hn.max.0 > 0 {
            w = w.min(hn.max.0);
        }
        if hn.max.1 > 0 {
            h = h.min(hn.max.1);
        }
        if hn.inc.0 > 1 {
            w = hn.base.0 + (w - hn.base.0) / hn.inc.0 * hn.inc.0;
        }
        if hn.inc.1 > 1 {
            h = hn.base.1 + (h - hn.base.1) / hn.inc.1 * hn.inc.1;
        }
        (w.max(1), h.max(1))
    }
}

/// A program object of the configuration: on the desktop or in the tray.
#[derive(Clone, Copy, PartialEq, Debug)]
enum ObjRef {
    Desk(usize),
    Tray(usize),
}

#[derive(Clone, PartialEq)]
enum DeskKind {
    Object(usize),
    /// A minimized window.
    Mini(Window),
}

/// An icon on the desktop, in a window of its own.
struct DeskIcon {
    win: Window,
    kind: DeskKind,
    x: i32,
    y: i32,
    /// Put somewhere by hand, so no longer laid out.
    placed: bool,
    selected: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum WcItem {
    Warp,
    Windows,
    ShutDown,
    Tray(usize),
    Clock,
}

struct WarpCenter {
    win: Window,
    pressed: Option<WcItem>,
    clock: String,
}

#[derive(Clone, Copy, PartialEq)]
enum ListKind {
    Programs,
    Windows,
}

/// A list in a window of ours that holds the keyboard while it is open: the
/// installed programs under a search field, or the Window List.
struct ListPanel {
    win: Window,
    kind: ListKind,
    w: i32,
    h: i32,
    rows: usize,
    apps: Vec<App>,
    wins: Vec<(Window, String)>,
    /// Indices into `apps` or `wins` that answer the search, best first.
    shown: Vec<usize>,
    query: String,
    sel: usize,
    scroll: usize,
    icons: HashMap<usize, Image>,
}

impl ListPanel {
    /// Where the rows begin, below the title bar and the search field.
    fn top(&self) -> i32 {
        match self.kind {
            ListKind::Programs => BY + TH + 8 + 24 + 8,
            ListKind::Windows => BY + TH + 8,
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
enum Action {
    Restore,
    Minimize,
    Maximize,
    FullScreen,
    Close,
    NextWindow,
    WindowList,
    Programs,
    Cascade,
    ShutDown,
    Open(ObjRef),
}

#[derive(Clone, PartialEq)]
struct MenuItem {
    /// Empty for a separator.
    label: String,
    key: &'static str,
    action: Option<Action>,
    enabled: bool,
    sub: Vec<MenuItem>,
}

fn item(label: &str, key: &'static str, action: Action) -> MenuItem {
    MenuItem { label: label.to_string(), key, action: Some(action), enabled: true, sub: Vec::new() }
}

fn separator() -> MenuItem {
    MenuItem { label: String::new(), key: "", action: None, enabled: false, sub: Vec::new() }
}

/// One pop-up on screen: the menu, or a submenu hanging off the level
/// before it. `path` leads from the menu's items to the ones shown.
struct Level {
    win: Window,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    path: Vec<usize>,
    hl: Option<usize>,
}

/// A pop-up menu. The pointer is grabbed while it is up.
struct Menu {
    items: Vec<MenuItem>,
    levels: Vec<Level>,
    /// The window its actions are about.
    target: Option<Window>,
    /// The button that brought it up has been let go.
    armed: bool,
}

fn items_at<'a>(items: &'a [MenuItem], path: &[usize]) -> &'a [MenuItem] {
    let mut cur = items;
    for &i in path {
        cur = &cur[i].sub;
    }
    cur
}

struct Panel {
    win: Window,
    w: i32,
    h: i32,
    pressed: Option<usize>,
}

enum Drag {
    None,
    Move { win: Window, dx: i32, dy: i32 },
    Resize { win: Window, dir: (i32, i32), sx: i32, sy: i32, orig: (i32, i32, i32, i32), cur: (i32, i32, i32, i32), drawn: bool },
    Button { win: Window, btn: Btn },
    Icon { i: usize, dx: i32, dy: i32, sx: i32, sy: i32, moved: bool },
    Wc,
    Panel,
}

struct Assets {
    dir: PathBuf,
    cache: HashMap<String, Option<Image>>,
}

impl Assets {
    fn get(&mut self, name: &str) -> Option<Image> {
        if let Some(hit) = self.cache.get(name) {
            return hit.clone();
        }
        let img = config::icon_path(&self.dir, name).and_then(|p| apps::load_png(&p));
        self.cache.insert(name.to_string(), img.clone());
        img
    }

    /// The small version of an icon: the original's own, or it scaled.
    fn mini(&mut self, name: &str) -> Option<Image> {
        if name.contains('/') {
            return self.get(name).map(|i| fit(&i, MINI));
        }
        self.get(&format!("{name}-mini")).or_else(|| self.get(name)).map(|i| fit(&i, MINI))
    }
}

/// An image no larger than `side` square: itself, or scaled down.
fn fit(img: &Image, side: i32) -> Image {
    if img.w <= side && img.h <= side {
        img.clone()
    } else {
        img.scaled(side, side)
    }
}

pub struct Wm {
    conn: RustConnection,
    root: Window,
    sw: i32,
    sh: i32,
    depth: u8,
    atoms: Atoms,
    gc: Gcontext,
    xor_gc: Gcontext,
    cfg: Config,
    assets: Assets,
    bold: Font,
    regular: Font,
    /// Pointer shapes: the arrow, and the eight ways of sizing.
    arrow: Cursor,
    sizers: HashMap<(i32, i32), Cursor>,
    /// Bottom-to-top stacking order.
    clients: Vec<Client>,
    focused: Option<Window>,
    desk: Vec<DeskIcon>,
    /// The desktop's bitmap, at the size of the screen.
    wall: Option<Image>,
    wall_pix: Pixmap,
    wc: Option<WarpCenter>,
    menu: Option<Menu>,
    panel: Option<Panel>,
    list: Option<ListPanel>,
    /// The list a button press has just put away, so that the same click
    /// on its button does not bring it straight back.
    list_closed: Option<ListKind>,
    /// Objects whose program was started and has no window yet.
    launching: Vec<(ObjRef, Instant)>,
    /// Keyboard mapping: first keycode, keysyms per keycode, keysyms.
    keymap: (u8, usize, Vec<u32>),
    drag: Drag,
    last_click: (Window, u32),
    /// Keycode, modifiers, action.
    keys: Vec<(Keycode, u16, Action)>,
    cmd_mask: u16,
    cascade: i32,
    running: bool,
    /// Set when the loop ended because `warpwm restart` asked for it.
    pub restart: bool,
}

fn px(argb: u32) -> u32 {
    argb & 0x00FF_FFFF
}

/// A line for `$XDG_RUNTIME_DIR/warpwm.log`, written only while the file
/// `warpwm-debug` exists next to it: what windows ask for and what they
/// get, to see why a program does not end up where it should.
fn debug(line: impl FnOnce() -> String) {
    use std::io::Write;
    static DIR: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    let Some(dir) = DIR.get_or_init(|| std::env::var_os("XDG_RUNTIME_DIR").map(Into::into)) else { return };
    if !dir.join("warpwm-debug").exists() {
        return;
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("warpwm.log")) {
        let _ = writeln!(f, "{}", line());
    }
}

/// The variable that names the close box's picture to the programs run here.
const CLOSE_ART_VAR: &str = "STAR_WM_CLOSE";

/// The imported close box, as the title bars draw it, if there is one.
fn close_art(data: &std::path::Path) -> Option<std::path::PathBuf> {
    let png = data.join("icons").join("button-close.png");
    png.is_file().then_some(png)
}

fn spawn(cmd: &str) {
    let mut c = Command::new("/bin/sh");
    c.arg("-c").arg(cmd).stdin(Stdio::null());
    // Everything launched from here must land on this X display, never on
    // the Wayland compositor we are nested in.
    c.env_remove("WAYLAND_DISPLAY")
        .env("XDG_SESSION_TYPE", "x11")
        .env("GDK_BACKEND", "x11")
        .env("QT_QPA_PLATFORM", "xcb")
        .env("SDL_VIDEODRIVER", "x11")
        .env("MOZ_ENABLE_WAYLAND", "0")
        .env("ELECTRON_OZONE_PLATFORM_HINT", "x11");
    // Their session bus is the one without the outer desktop's portal.
    if let Some(bus) = crate::busproxy::address() {
        c.env("DBUS_SESSION_BUS_ADDRESS", bus);
    }
    // Programs that draw close boxes of their own, as Starfold's panes do,
    // use this window manager's, so a close looks the same everywhere. An
    // outer desktop's is never passed on.
    match close_art(&config::data_dir()) {
        Some(png) => c.env(CLOSE_ART_VAR, png),
        None => c.env_remove(CLOSE_ART_VAR),
    };
    // Arch's chromium wrapper appends these after chromium-flags.conf, which
    // on a Wayland desktop usually forces the Wayland backend.
    let flags = std::env::var("CHROMIUM_USER_FLAGS").unwrap_or_default();
    c.env("CHROMIUM_USER_FLAGS", format!("{flags} --ozone-platform=x11").trim());
    match c.spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => eprintln!("warpwm: cannot run `{cmd}`: {e}"),
    }
}

/// The date and time the WarpCenter shows.
/// The bold and the regular font: the outlines when `smooth_fonts` asks for
/// them and they are there, else the screen fonts.
fn fonts(cfg: &Config) -> (Font, Font) {
    let dir = config::data_dir().join("fonts");
    let smooth = |name: &str| cfg.smooth_fonts.then(|| Font::outline(&dir.join(name), cfg.font_size)).flatten();
    if cfg.smooth_fonts && !dir.join("WorkplaceSans.ttf").exists() {
        eprintln!("warpwm: smooth_fonts is set but {} is missing", dir.join("WorkplaceSans.ttf").display());
    }
    (
        smooth("WorkplaceSans-Bold.ttf").unwrap_or_else(|| Font::load("WarpSans-Bold", 9, include_str!("../fonts/helvB12.bdf"))),
        smooth("WorkplaceSans.ttf").unwrap_or_else(|| Font::load("WarpSans", 9, include_str!("../fonts/helvR12.bdf"))),
    )
}

fn clock_text() -> String {
    let mut buf = [0u8; 64];
    // SAFETY: plain libc calls on local buffers.
    let n = unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        libc::strftime(buf.as_mut_ptr().cast(), buf.len(), c"%b %e   %H:%M".as_ptr(), &tm)
    };
    String::from_utf8_lossy(&buf[..n]).into_owned()
}

/// A raised or sunken square of button face, as the title bar and the
/// WarpCenter have them.
fn button_face(img: &mut Image, x: i32, y: i32, w: i32, h: i32, down: bool) {
    img.fill(x, y, w, h, GREY);
    if down {
        img.bevel(x, y, w, h, SHADOW, WHITE);
    } else {
        img.bevel(x, y, w, h, WHITE, SHADOW);
        img.hline(x, y + h - 1, w, BLACK);
        img.vline(x + w - 1, y, h, BLACK);
        img.hline(x + 1, y + h - 2, w - 2, SHADOW);
        img.vline(x + w - 2, y + 1, h - 2, SHADOW);
    }
}

/// A WarpCenter button from below the bar's top row of grey to its bottom
/// edge: one pixel of white above and left, one of black below and right,
/// the black bottoms of the buttons making the bar's bottom edge. Sunk
/// when pressed, or for a tray object that has a window open.
fn wc_button(img: &mut Image, x: i32, w: i32, sunk: bool) {
    let (y, h) = (1, WC_H - 1);
    let (lit, dark) = if sunk { (BLACK, WHITE) } else { (WHITE, BLACK) };
    img.hline(x, y, w, lit);
    img.vline(x, y, h, lit);
    img.hline(x, y + h - 1, w, dark);
    img.vline(x + w - 1, y, h, dark);
}

/// Where an icon `h` high goes in a WarpCenter button: Warp 4 leaves the
/// odd spare pixel above it.
fn wc_icon_y(h: i32) -> i32 {
    2 + (WC_H - 3 - h + 1) / 2
}

/// The sizing border of a `w` by `h` frame whose corner is at (`ox`, `oy`)
/// of the image; what falls outside the image is clipped away. From the
/// outside in: dark, light and the face on the left and top; black, dark
/// and the face on the right and bottom.
fn paint_border(img: &mut Image, ox: i32, oy: i32, w: i32, h: i32) {
    img.fill(ox, oy, w, BY, GREY);
    img.fill(ox, oy + h - BY, w, BY, GREY);
    img.fill(ox, oy, BX, h, GREY);
    img.fill(ox + w - BX, oy, BX, h, GREY);
    img.hline(ox, oy, w, SHADOW);
    img.vline(ox, oy, h, SHADOW);
    img.hline(ox + 1, oy + 1, w - 2, WHITE);
    img.vline(ox + 1, oy + 1, h - 2, WHITE);
    img.hline(ox + 1, oy + h - 2, w - 2, SHADOW);
    img.vline(ox + w - 2, oy + 1, h - 2, SHADOW);
    img.hline(ox, oy + h - 1, w, BLACK);
    img.vline(ox + w - 1, oy, h, BLACK);
}

impl Wm {
    pub fn new() -> Res<Wm> {
        let (conn, screen_num) = x11rb::connect(None)?;
        let setup = conn.setup();
        let screen = &setup.roots[screen_num];
        let (root, depth) = (screen.root, screen.root_depth);
        let (sw, sh) = (screen.width_in_pixels as i32, screen.height_in_pixels as i32);
        let fmt = setup.pixmap_formats.iter().find(|f| f.depth == depth);
        if fmt.map(|f| f.bits_per_pixel) != Some(32) || setup.image_byte_order != ImageOrder::LSB_FIRST {
            return Err("warpwm needs a 24/32-bit TrueColor, LSB-first X display".into());
        }

        // Become the window manager. Presses on the desktop itself are ours
        // too: its pop-up menu.
        let mask = EventMask::SUBSTRUCTURE_REDIRECT
            | EventMask::SUBSTRUCTURE_NOTIFY
            | EventMask::STRUCTURE_NOTIFY
            | EventMask::PROPERTY_CHANGE
            | EventMask::BUTTON_PRESS
            | EventMask::BUTTON_RELEASE;
        if conn
            .change_window_attributes(root, &ChangeWindowAttributesAux::new().event_mask(mask))?
            .check()
            .is_err()
        {
            return Err("another window manager is already running on this display".into());
        }

        let atoms = Atoms::new(&conn)?.reply()?;
        let cfg = config::load();
        let gc = conn.generate_id()?;
        conn.create_gc(gc, root, &CreateGCAux::new().graphics_exposures(0))?;
        let xor_gc = conn.generate_id()?;
        conn.create_gc(
            xor_gc,
            root,
            &CreateGCAux::new()
                .function(GX::XOR)
                .foreground(0x00FF_FFFF)
                .subwindow_mode(SubwindowMode::INCLUDE_INFERIORS)
                .graphics_exposures(0),
        )?;

        // Pointer shapes from the server's cursor font.
        let font = conn.generate_id()?;
        conn.open_font(font, b"cursor")?;
        let glyph = |g: u16| -> Res<Cursor> {
            let c = conn.generate_id()?;
            conn.create_glyph_cursor(c, font, font, g, g + 1, 0, 0, 0, 0xFFFF, 0xFFFF, 0xFFFF)?;
            Ok(c)
        };
        let arrow = glyph(68)?;
        let mut sizers = HashMap::new();
        for (dir, g) in [
            ((-1, 0), 108),
            ((1, 0), 108),
            ((0, -1), 116),
            ((0, 1), 116),
            ((-1, -1), 134),
            ((1, -1), 136),
            ((-1, 1), 12),
            ((1, 1), 14),
        ] {
            sizers.insert(dir, glyph(g)?);
        }
        conn.change_window_attributes(
            root,
            &ChangeWindowAttributesAux::new().background_pixel(px(cfg.background)).cursor(arrow),
        )?;
        conn.clear_area(false, root, 0, 0, 0, 0)?;

        let assets = Assets { dir: config::data_dir(), cache: HashMap::new() };
        if cfg.hide_portal {
            crate::busproxy::start();
        }
        let (bold, regular) = fonts(&cfg);
        let mut wm = Wm {
            conn,
            root,
            sw,
            sh,
            depth,
            atoms,
            gc,
            xor_gc,
            cfg,
            assets,
            bold,
            regular,
            arrow,
            sizers,
            clients: Vec::new(),
            focused: None,
            desk: Vec::new(),
            wall: None,
            wall_pix: NONE,
            wc: None,
            menu: None,
            panel: None,
            list: None,
            list_closed: None,
            launching: Vec::new(),
            keymap: (8, 1, Vec::new()),
            drag: Drag::None,
            last_click: (NONE, 0),
            keys: Vec::new(),
            cmd_mask: 0,
            cascade: 0,
            running: true,
            restart: false,
        };
        wm.setup_ewmh()?;
        wm.setup_keys()?;
        wm.set_wallpaper()?;
        wm.create_warpcenter()?;
        wm.create_desktop()?;
        if !wm.assets.dir.join("icons").is_dir() {
            eprintln!(
                "warpwm: no original icons in {} -- run `warpwm import <OS/2 Warp 4 CD image>`",
                wm.assets.dir.display()
            );
        }
        // Adopt windows that already exist.
        let tree = wm.conn.query_tree(root)?.reply()?;
        for w in tree.children {
            let attrs = wm.conn.get_window_attributes(w)?.reply();
            if attrs.is_ok_and(|a| !a.override_redirect && a.map_state == MapState::VIEWABLE) {
                wm.manage(w)?;
            }
        }
        wm.sync()?;
        wm.conn.flush()?;
        Ok(wm)
    }

    // ---- small helpers --------------------------------------------------

    fn put(&self, win: Window, img: &Image, x: i32, y: i32) -> Res<()> {
        let data = img.bgrx();
        let row = img.w as usize * 4;
        let rows_per = (200_000 / row).max(1);
        let mut y0 = 0usize;
        while y0 < img.h as usize {
            let n = rows_per.min(img.h as usize - y0);
            self.conn.put_image(
                ImageFormat::Z_PIXMAP,
                win,
                self.gc,
                img.w as u16,
                n as u16,
                x as i16,
                (y + y0 as i32) as i16,
                0,
                self.depth,
                &data[y0 * row..(y0 + n) * row],
            )?;
            y0 += n;
        }
        Ok(())
    }

    fn make_window(&self, x: i32, y: i32, w: i32, h: i32, bg: u32) -> Res<Window> {
        let win = self.conn.generate_id()?;
        self.conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            win,
            self.root,
            x as i16,
            y as i16,
            w.max(1) as u16,
            h.max(1) as u16,
            0,
            WindowClass::INPUT_OUTPUT,
            x11rb::COPY_FROM_PARENT,
            &CreateWindowAux::new()
                .override_redirect(1)
                .background_pixel(px(bg))
                .event_mask(
                    EventMask::EXPOSURE
                        | EventMask::BUTTON_PRESS
                        | EventMask::BUTTON_RELEASE
                        | EventMask::BUTTON_MOTION,
                ),
        )?;
        Ok(win)
    }

    fn prop(&self, win: Window, atom: Atom) -> Option<GetPropertyReply> {
        let r = self.conn.get_property(false, win, atom, AtomEnum::ANY, 0, 1 << 20).ok()?.reply().ok()?;
        (r.type_ != NONE).then_some(r)
    }

    fn prop32(&self, win: Window, atom: Atom) -> Vec<u32> {
        self.prop(win, atom).and_then(|r| r.value32().map(|v| v.collect())).unwrap_or_default()
    }

    fn idx(&self, win: Window) -> Option<usize> {
        self.clients.iter().position(|c| c.win == win)
    }

    fn idx_frame(&self, frame: Window) -> Option<usize> {
        self.clients.iter().position(|c| c.frame == frame)
    }

    /// The top of the room windows have: below the WarpCenter.
    fn work_top(&self) -> i32 {
        if self.wc.is_some() { WC_H } else { 0 }
    }

    /// Baseline that centres a line of `font` in a band `h` high at `y`.
    fn baseline(font: &Font, y: i32, h: i32) -> i32 {
        y + (h - font.height()) / 2 + font.ascent
    }

    fn setup_ewmh(&self) -> Res<()> {
        let a = &self.atoms;
        let check = self.conn.generate_id()?;
        self.conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            check,
            self.root,
            -10,
            -10,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            x11rb::COPY_FROM_PARENT,
            &CreateWindowAux::new().override_redirect(1),
        )?;
        for w in [self.root, check] {
            self.conn.change_property32(PropMode::REPLACE, w, a._NET_SUPPORTING_WM_CHECK, AtomEnum::WINDOW, &[check])?;
        }
        self.conn.change_property8(PropMode::REPLACE, check, a._NET_WM_NAME, a.UTF8_STRING, b"warpwm")?;
        if let Some(font) = self.cfg.app_font.clone() {
            // Act as the XSETTINGS manager so toolkits take their interface
            // font from us rather than from the host desktop's settings.
            let blob = xsettings(&[("Gtk/FontName", &font)]);
            self.conn.change_property8(PropMode::REPLACE, check, a._XSETTINGS_SETTINGS, a._XSETTINGS_SETTINGS, &blob)?;
            self.conn.set_selection_owner(check, a._XSETTINGS_S0, x11rb::CURRENT_TIME)?;
            let ev = ClientMessageEvent::new(32, self.root, a.MANAGER, [x11rb::CURRENT_TIME, a._XSETTINGS_S0, check, 0, 0]);
            self.conn.send_event(false, self.root, EventMask::STRUCTURE_NOTIFY, ev)?;
        }
        let supported = [
            a._NET_SUPPORTED,
            a._NET_SUPPORTING_WM_CHECK,
            a._NET_WM_NAME,
            a._NET_ACTIVE_WINDOW,
            a._NET_CLIENT_LIST,
            a._NET_CLOSE_WINDOW,
            a._NET_FRAME_EXTENTS,
            a._NET_WM_ICON,
            a._NET_WM_STATE,
            a._NET_WM_STATE_FULLSCREEN,
            a._NET_WM_STATE_HIDDEN,
            a._NET_WM_STATE_MAXIMIZED_VERT,
            a._NET_WM_STATE_MAXIMIZED_HORZ,
            a._NET_WM_WINDOW_TYPE,
            a._NET_WM_WINDOW_TYPE_NORMAL,
            a._NET_WM_WINDOW_TYPE_DIALOG,
        ];
        self.conn.change_property32(PropMode::REPLACE, self.root, a._NET_SUPPORTED, AtomEnum::ATOM, &supported)?;
        Ok(())
    }

    fn load_keymap(&mut self) -> Res<()> {
        let setup = self.conn.setup();
        let (min, max) = (setup.min_keycode, setup.max_keycode);
        let map = self.conn.get_keyboard_mapping(min, max - min + 1)?.reply()?;
        self.keymap = (min, (map.keysyms_per_keycode as usize).max(1), map.keysyms);
        Ok(())
    }

    /// The keysym a key press stands for, with Shift and Caps Lock applied.
    fn keysym(&self, e: &KeyPressEvent) -> u32 {
        let (min, per, syms) = &self.keymap;
        let at = (e.detail.saturating_sub(*min)) as usize * per;
        let plain = syms.get(at).copied().unwrap_or(0);
        let shifted = if *per > 1 { syms.get(at + 1).copied().unwrap_or(0) } else { 0 };
        let state = u16::from(e.state);
        let (shift, lock) = (state & 1 != 0, state & 2 != 0);
        let letter = (0x61..=0x7a).contains(&plain);
        if shift && shifted != 0 {
            shifted
        } else if (shift || lock) && letter {
            plain - 0x20
        } else {
            plain
        }
    }

    fn setup_keys(&mut self) -> Res<()> {
        self.load_keymap()?;
        let (alt, ctrl) = (u16::from(ModMask::M1), u16::from(ModMask::CONTROL));
        let mut wanted: Vec<(u32, u16, Action)> = Vec::new();
        self.cmd_mask = match self.cfg.command_key {
            CommandKey::Alt => alt,
            CommandKey::Super => u16::from(ModMask::M4),
            CommandKey::None => 0,
        };
        if self.cmd_mask != 0 {
            wanted.push((' ' as u32, self.cmd_mask, Action::Programs));
            // Home: what took a windowed session to the full screen.
            wanted.push((0xff50, self.cmd_mask, Action::FullScreen));
        }
        if self.cfg.pm_keys {
            wanted.extend([
                (0xffc1, alt, Action::Close),       // F4
                (0xffc2, alt, Action::Restore),     // F5
                (0xffc6, alt, Action::Minimize),    // F9
                (0xffc7, alt, Action::Maximize),    // F10
                (0xffc8, alt, Action::Minimize),    // F11: hide
                (0xff1b, alt, Action::NextWindow),  // Esc
                (0xff09, alt, Action::NextWindow),  // Tab
                (0xff1b, ctrl, Action::WindowList), // Esc
            ]);
        }
        let (min, per) = (self.keymap.0, self.keymap.1);
        for (sym, mods, action) in wanted {
            let code = self.keymap.2.chunks(per).position(|syms| syms.first() == Some(&sym));
            let Some(code) = code else { continue };
            let code = min + code as u8;
            self.keys.push((code, mods, action));
            // Also with Caps Lock and Num Lock held.
            for extra in [0, u16::from(ModMask::LOCK), u16::from(ModMask::M2), u16::from(ModMask::LOCK | ModMask::M2)] {
                self.conn.grab_key(true, self.root, ModMask::from(mods | extra), code, GrabMode::ASYNC, GrabMode::ASYNC)?;
            }
        }
        Ok(())
    }

    // ---- client management ----------------------------------------------

    fn read_title(&self, win: Window) -> String {
        let r = self.prop(win, self.atoms._NET_WM_NAME).or_else(|| self.prop(win, AtomEnum::WM_NAME.into()));
        match r {
            Some(r) if r.type_ == self.atoms.UTF8_STRING || std::str::from_utf8(&r.value).is_ok() => {
                String::from_utf8_lossy(&r.value).into_owned()
            }
            Some(r) => r.value.iter().map(|&b| b as char).collect(),
            None => String::new(),
        }
    }

    fn read_hints(&self, win: Window) -> SizeHints {
        let v = self.prop32(win, AtomEnum::WM_NORMAL_HINTS.into());
        let mut h = SizeHints::default();
        if v.len() < 11 {
            return h;
        }
        let flags = v[0];
        let g = |i: usize| v.get(i).copied().unwrap_or(0) as i32;
        h.user_pos = flags & 1 != 0;
        if flags & 16 != 0 {
            h.min = (g(5), g(6));
        }
        if flags & 32 != 0 {
            h.max = (g(7), g(8));
        }
        if flags & 64 != 0 {
            h.inc = (g(9), g(10));
        }
        if flags & 256 != 0 && v.len() >= 17 {
            h.base = (g(15), g(16));
        } else {
            h.base = h.min;
        }
        h
    }

    fn read_net_icon(&self, win: Window) -> Option<Image> {
        let v = self.prop32(win, self.atoms._NET_WM_ICON);
        let mut best: Option<(i32, i32, usize)> = None;
        let mut i = 0;
        while i + 2 <= v.len() {
            let (w, h) = (v[i] as i32, v[i + 1] as i32);
            if w <= 0 || h <= 0 || w > 1024 || h > 1024 || i + 2 + (w * h) as usize > v.len() {
                break;
            }
            let better = match best {
                None => true,
                Some((bw, _, _)) => (bw < ICON && w > bw) || (w >= ICON && w < bw),
            };
            if better {
                best = Some((w, h, i + 2));
            }
            i += 2 + (w * h) as usize;
        }
        let (w, h, off) = best?;
        let mut img = Image::new(w, h, 0);
        for (k, &p) in v[off..off + (w * h) as usize].iter().enumerate() {
            let a = p >> 24;
            let m = |sh: u32| (((p >> sh) & 0xFF) * a / 255) << sh;
            img.px[k] = a << 24 | m(16) | m(8) | m(0);
        }
        Some(if (w, h) == (ICON, ICON) { img } else { img.scaled(ICON, ICON) })
    }

    fn manage(&mut self, win: Window) -> Res<()> {
        if self.idx(win).is_some() || self.is_own(win) {
            return Ok(());
        }
        let Ok(geom) = self.conn.get_geometry(win)?.reply() else { return Ok(()) };
        let a = self.atoms;

        let (mut instance, mut class) = (String::new(), String::new());
        if let Some(r) = self.prop(win, AtomEnum::WM_CLASS.into()) {
            let mut parts = r.value.split(|&b| b == 0).map(|s| String::from_utf8_lossy(s).into_owned());
            instance = parts.next().unwrap_or_default();
            class = parts.next().unwrap_or_default();
        }
        if class.is_empty() {
            class = if instance.is_empty() { "Unknown".into() } else { instance.clone() };
        }
        let transient_for =
            self.prop32(win, AtomEnum::WM_TRANSIENT_FOR.into()).first().copied().filter(|&w| w != NONE && w != self.root);
        let types = self.prop32(win, a._NET_WM_WINDOW_TYPE);
        let undecorated = [
            a._NET_WM_WINDOW_TYPE_DOCK,
            a._NET_WM_WINDOW_TYPE_DESKTOP,
            a._NET_WM_WINDOW_TYPE_SPLASH,
            a._NET_WM_WINDOW_TYPE_NOTIFICATION,
            a._NET_WM_WINDOW_TYPE_TOOLTIP,
            a._NET_WM_WINDOW_TYPE_MENU,
            a._NET_WM_WINDOW_TYPE_DROPDOWN_MENU,
            a._NET_WM_WINDOW_TYPE_POPUP_MENU,
            a._NET_WM_WINDOW_TYPE_COMBO,
            a._NET_WM_WINDOW_TYPE_DND,
        ];
        let decorated = !types.iter().any(|t| undecorated.contains(t));
        let panel = transient_for.is_some()
            || types.contains(&a._NET_WM_WINDOW_TYPE_DIALOG)
            || types.contains(&a._NET_WM_WINDOW_TYPE_UTILITY);
        let protocols = self.prop32(win, a.WM_PROTOCOLS);
        let wm_hints = self.prop32(win, AtomEnum::WM_HINTS.into());
        let accepts_input = !(wm_hints.len() >= 2 && wm_hints[0] & 1 != 0 && wm_hints[1] == 0);
        let start_iconic = wm_hints.len() >= 3 && wm_hints[0] & 2 != 0 && wm_hints[2] == 3;
        let covers = !panel && geom.width as i32 >= self.sw && geom.height as i32 >= self.sh;
        let state = self.prop32(win, a._NET_WM_STATE);
        let want_fullscreen = covers || state.contains(&a._NET_WM_STATE_FULLSCREEN);
        let want_max = state.contains(&a._NET_WM_STATE_MAXIMIZED_VERT) && state.contains(&a._NET_WM_STATE_MAXIMIZED_HORZ);
        debug(|| {
            format!(
                "manage {win:#x} {class} {}x{}+{}+{} decorated={decorated} panel={panel} fullscreen={want_fullscreen} screen={}x{}",
                geom.width, geom.height, geom.x, geom.y, self.sw, self.sh
            )
        });

        let mut c = Client {
            win,
            frame: NONE,
            x: geom.x as i32,
            y: geom.y as i32,
            w: geom.width as i32,
            h: geom.height as i32,
            title: self.read_title(win),
            class,
            instance,
            transient_for,
            panel,
            hints: self.read_hints(win),
            wm_delete: protocols.contains(&a.WM_DELETE_WINDOW),
            wm_take_focus: protocols.contains(&a.WM_TAKE_FOCUS),
            accepts_input,
            decorated,
            fullscreen: false,
            implied: false,
            maximized: false,
            saved: (0, 0, 0, 0),
            saved_max: (0, 0, 0, 0),
            mini: false,
            net_icon: self.read_net_icon(win),
            icon: Image::new(1, 1, 0),
            pressed: None,
            zone: (0, 0),
        };
        c.icon = fit(&self.icon_for(&c), MINI);

        // Placement.
        let top = self.work_top();
        let parent = transient_for.and_then(|t| self.idx(t));
        if let Some(p) = parent {
            let p = &self.clients[p];
            c.x = p.x + (p.fw() - c.fw()) / 2;
            c.y = p.y + (p.fh() - c.fh()) / 3;
        } else if !decorated {
            // Docks, splash screens and the like say where they want to be.
        } else if c.hints.user_pos || (c.x > 0 && c.y > 0) {
            c.x -= c.left();
            c.y -= c.top();
        } else if panel {
            c.x = (self.sw - c.fw()) / 2;
            c.y = top + (self.sh - top - c.fh()) / 3;
        } else {
            let step = self.cascade % 8;
            self.cascade += 1;
            c.x = CELL_W + 24 + step * (TH + 4);
            c.y = top + 24 + step * (TH + 4);
        }
        if decorated {
            c.fit_height(self.sh - top);
            c.x = c.x.clamp(-(c.fw() - 40), (self.sw - 40).max(0));
            c.y = c.y.clamp(top, (self.sh - BY - TH).max(top));
            // A new window opens with its bottom border on screen.
            c.y = c.y.min((self.sh - c.fh()).max(top));
        }

        let frame = self.conn.generate_id()?;
        self.conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            frame,
            self.root,
            c.x as i16,
            c.y as i16,
            c.fw() as u16,
            c.fh() as u16,
            0,
            WindowClass::INPUT_OUTPUT,
            x11rb::COPY_FROM_PARENT,
            &CreateWindowAux::new().override_redirect(1).background_pixel(px(GREY)).event_mask(
                EventMask::SUBSTRUCTURE_REDIRECT
                    | EventMask::SUBSTRUCTURE_NOTIFY
                    | EventMask::EXPOSURE
                    | EventMask::BUTTON_PRESS
                    | EventMask::BUTTON_RELEASE
                    | EventMask::POINTER_MOTION,
            ),
        )?;
        c.frame = frame;
        self.conn.change_save_set(SetMode::INSERT, win)?;
        self.conn.configure_window(
            win,
            &ConfigureWindowAux::new().border_width(0).width(c.w as u32).height(c.h as u32),
        )?;
        self.conn.change_window_attributes(
            win,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )?;
        self.conn.reparent_window(win, frame, c.left() as i16, c.top() as i16)?;
        // Click-to-focus: the first press on a client is intercepted, used to
        // focus and raise, then replayed to the client.
        // Not the wheel: a grab on it makes the pointer seem to leave and
        // re-enter the windows inside the client at every notch, and GTK
        // forgets where the wheel was each time it does.
        for button in [ButtonIndex::M1, ButtonIndex::M2, ButtonIndex::M3] {
            self.conn.grab_button(false, win, EventMask::BUTTON_PRESS, GrabMode::SYNC, GrabMode::ASYNC, NONE, NONE, button, ModMask::ANY)?;
        }
        self.conn.map_window(win)?;
        let ext = [c.left() as u32, c.left() as u32, c.top() as u32, c.bottom() as u32];
        self.conn.change_property32(PropMode::REPLACE, win, a._NET_FRAME_EXTENTS, AtomEnum::CARDINAL, &ext)?;

        c.mini = start_iconic;
        self.clients.push(c);
        self.clear_launching();
        self.set_wm_state(win)?;
        if want_max && !want_fullscreen {
            self.set_maximized(win, true)?;
        }
        if want_fullscreen {
            self.set_fullscreen(win, true)?;
            if let Some(i) = self.idx(win) {
                self.clients[i].implied = covers;
            }
        }
        self.send_configure(win)?;
        if !start_iconic {
            self.conn.map_window(frame)?;
            self.focus(Some(win))?;
        }
        self.sync()?;
        Ok(())
    }

    fn unmanage(&mut self, win: Window, destroyed: bool) -> Res<()> {
        let Some(i) = self.idx(win) else { return Ok(()) };
        let c = self.clients.remove(i);
        if !destroyed {
            self.conn.reparent_window(win, self.root, (c.x + c.left()) as i16, (c.y + c.top()) as i16)?;
            self.conn.change_save_set(SetMode::DELETE, win)?;
            self.conn.delete_property(win, self.atoms.WM_STATE)?;
        }
        self.conn.destroy_window(c.frame)?;
        if matches!(self.drag, Drag::Move { win: w, .. } | Drag::Button { win: w, .. } if w == win) {
            self.drag = Drag::None;
        }
        if let Drag::Resize { win: w, cur, drawn, .. } = self.drag {
            if w == win {
                if drawn {
                    self.outline(cur)?;
                }
                self.drag = Drag::None;
            }
        }
        if self.menu.as_ref().is_some_and(|m| m.target == Some(win)) {
            self.close_menu()?;
        }
        if self.list.as_ref().is_some_and(|l| l.kind == ListKind::Windows) {
            self.close_list()?;
        }
        if self.focused == Some(win) {
            self.focused = None;
            // Prefer the window this one was a dialog of.
            let next = c.transient_for.filter(|&t| self.idx(t).is_some_and(|i| self.clients[i].visible()));
            match next {
                Some(t) => self.focus(Some(t))?,
                None => self.focus_top()?,
            }
        }
        self.sync()?;
        Ok(())
    }

    fn set_wm_state(&self, win: Window) -> Res<()> {
        let Some(i) = self.idx(win) else { return Ok(()) };
        let c = &self.clients[i];
        let state = if c.visible() { 1u32 } else { 3 };
        self.conn.change_property32(PropMode::REPLACE, win, self.atoms.WM_STATE, self.atoms.WM_STATE, &[state, NONE])?;
        let mut net = Vec::new();
        if c.fullscreen {
            net.push(self.atoms._NET_WM_STATE_FULLSCREEN);
        }
        if c.maximized {
            net.extend([self.atoms._NET_WM_STATE_MAXIMIZED_VERT, self.atoms._NET_WM_STATE_MAXIMIZED_HORZ]);
        }
        if !c.visible() {
            net.push(self.atoms._NET_WM_STATE_HIDDEN);
        }
        self.conn.change_property32(PropMode::REPLACE, win, self.atoms._NET_WM_STATE, AtomEnum::ATOM, &net)?;
        Ok(())
    }

    /// Tell the client where it is in root coordinates (ICCCM 4.1.5).
    fn send_configure(&self, win: Window) -> Res<()> {
        let Some(i) = self.idx(win) else { return Ok(()) };
        let c = &self.clients[i];
        let ev = ConfigureNotifyEvent {
            response_type: CONFIGURE_NOTIFY_EVENT,
            sequence: 0,
            event: win,
            window: win,
            above_sibling: NONE,
            x: (c.x + c.left()) as i16,
            y: (c.y + c.top()) as i16,
            width: c.w as u16,
            height: c.h as u16,
            border_width: 0,
            override_redirect: false,
        };
        self.conn.send_event(false, win, EventMask::STRUCTURE_NOTIFY, ev)?;
        Ok(())
    }

    /// Push the client's geometry to the server.
    fn apply_geometry(&mut self, win: Window) -> Res<()> {
        let Some(i) = self.idx(win) else { return Ok(()) };
        let c = &self.clients[i];
        self.conn.configure_window(
            c.frame,
            &ConfigureWindowAux::new().x(c.x).y(c.y).width(c.fw() as u32).height(c.fh() as u32),
        )?;
        self.conn.configure_window(
            win,
            &ConfigureWindowAux::new().x(c.left()).y(c.top()).width(c.w as u32).height(c.h as u32),
        )?;
        let ext = [c.left() as u32, c.left() as u32, c.top() as u32, c.bottom() as u32];
        self.conn.change_property32(PropMode::REPLACE, win, self.atoms._NET_FRAME_EXTENTS, AtomEnum::CARDINAL, &ext)?;
        self.send_configure(win)?;
        self.draw_frame(i)?;
        Ok(())
    }

    fn set_fullscreen(&mut self, win: Window, on: bool) -> Res<()> {
        let Some(i) = self.idx(win) else { return Ok(()) };
        let (sw, sh) = (self.sw, self.sh);
        let c = &mut self.clients[i];
        debug(|| format!("fullscreen {win:#x} {} {} -> {on} screen={sw}x{sh}", c.class, c.fullscreen));
        if c.fullscreen == on {
            return Ok(());
        }
        if on {
            c.saved = (c.x, c.y, c.w, c.h);
            c.fullscreen = true;
            (c.x, c.y, c.w, c.h) = (0, 0, sw, sh);
        } else {
            (c.fullscreen, c.implied) = (false, false);
            (c.x, c.y, c.w, c.h) = c.saved;
        }
        self.apply_geometry(win)?;
        self.set_wm_state(win)?;
        self.restack()?;
        Ok(())
    }

    /// The geometry of a maximized window: its border off the screen's
    /// edges, its title bar under the WarpCenter.
    fn max_geometry(&self) -> (i32, i32, i32, i32) {
        let top = self.work_top();
        (-BX, top - BY, self.sw, self.sh - top - TH)
    }

    fn set_maximized(&mut self, win: Window, on: bool) -> Res<()> {
        let Some(i) = self.idx(win) else { return Ok(()) };
        let max = self.max_geometry();
        let c = &mut self.clients[i];
        if c.maximized == on || !c.decorated || (on && !c.resizable()) {
            return Ok(());
        }
        if c.fullscreen {
            // Under the full screen: change what it will come back to.
            c.maximized = on;
            if on {
                c.saved_max = c.saved;
                c.saved = max;
            } else {
                c.saved = c.saved_max;
            }
            return self.set_wm_state(win);
        }
        if on {
            c.saved_max = (c.x, c.y, c.w, c.h);
            c.maximized = true;
            (c.x, c.y, c.w, c.h) = max;
        } else {
            c.maximized = false;
            (c.x, c.y, c.w, c.h) = c.saved_max;
        }
        self.apply_geometry(win)?;
        self.set_wm_state(win)
    }

    // ---- focus and stacking ---------------------------------------------

    fn focus(&mut self, win: Option<Window>) -> Res<()> {
        let old = self.focused;
        self.focused = win;
        match win.and_then(|w| self.idx(w)) {
            Some(i) => {
                // Raise, keeping dialogs above the window they belong to.
                let c = self.clients.remove(i);
                self.clients.push(c);
                let w = win.unwrap();
                let mut k = 0;
                while k < self.clients.len() - 1 {
                    if self.clients[k].transient_for == Some(w) {
                        let t = self.clients.remove(k);
                        self.clients.push(t);
                        // The focused window must stay last among the rest,
                        // so do not advance: the next element shifted down.
                        if self.clients.iter().skip(k).all(|c| c.transient_for == Some(w) || c.win == w) {
                            break;
                        }
                    } else {
                        k += 1;
                    }
                }
                let c = &self.clients[self.idx(w).unwrap()];
                if c.accepts_input {
                    self.conn.set_input_focus(InputFocus::POINTER_ROOT, w, CURRENT_TIME)?;
                }
                if c.wm_take_focus {
                    let ev = ClientMessageEvent::new(
                        32,
                        w,
                        self.atoms.WM_PROTOCOLS,
                        [self.atoms.WM_TAKE_FOCUS, CURRENT_TIME, 0, 0, 0],
                    );
                    self.conn.send_event(false, w, EventMask::NO_EVENT, ev)?;
                }
                self.conn.change_property32(
                    PropMode::REPLACE,
                    self.root,
                    self.atoms._NET_ACTIVE_WINDOW,
                    AtomEnum::WINDOW,
                    &[w],
                )?;
            }
            None => {
                self.focused = None;
                self.conn.set_input_focus(InputFocus::POINTER_ROOT, self.root, CURRENT_TIME)?;
                self.conn.change_property32(
                    PropMode::REPLACE,
                    self.root,
                    self.atoms._NET_ACTIVE_WINDOW,
                    AtomEnum::WINDOW,
                    &[NONE],
                )?;
            }
        }
        self.restack()?;
        if old != self.focused {
            for i in 0..self.clients.len() {
                self.draw_frame(i)?;
            }
        }
        Ok(())
    }

    fn focus_top(&mut self) -> Res<()> {
        let next = self.clients.iter().rev().find(|c| c.visible() && c.decorated).map(|c| c.win);
        self.focus(next)
    }

    /// Bottom to top: desktop icons, windows, the WarpCenter, a fullscreen
    /// active window, our lists and message box, the menu.
    fn restack(&self) -> Res<()> {
        let mut order: Vec<Window> = self.desk.iter().map(|t| t.win).collect();
        let fs = self
            .focused
            .and_then(|w| self.idx(w))
            .filter(|&i| self.clients[i].fullscreen)
            .map(|i| self.clients[i].frame);
        order.extend(self.clients.iter().map(|c| c.frame).filter(|&f| Some(f) != fs));
        order.extend(self.wc.as_ref().map(|w| w.win));
        order.extend(fs);
        // Dialogs of a fullscreen window stay above it.
        if fs.is_some() {
            let w = self.focused.unwrap();
            order.extend(self.clients.iter().filter(|c| c.transient_for == Some(w)).map(|c| c.frame));
        }
        order.extend(self.list.as_ref().map(|l| l.win));
        order.extend(self.panel.as_ref().map(|p| p.win));
        if let Some(m) = &self.menu {
            order.extend(m.levels.iter().map(|l| l.win));
        }
        // Raising every window in turn makes each one repaint, which shows
        // as a flicker: move only what is out of place.
        let now = self.conn.query_tree(self.root)?.reply()?.children;
        let current: Vec<Window> = now.iter().copied().filter(|w| order.contains(w)).collect();
        if current == order {
            return Ok(());
        }
        // From the top down, each under the one above it; the server leaves
        // a window alone that is already there.
        let mut above: Option<Window> = None;
        for &w in order.iter().rev() {
            let aux = match above {
                Some(sibling) => ConfigureWindowAux::new().sibling(sibling).stack_mode(StackMode::BELOW),
                None => ConfigureWindowAux::new().stack_mode(StackMode::ABOVE),
            };
            self.conn.configure_window(w, &aux)?;
            above = Some(w);
        }
        Ok(())
    }

    // ---- frame drawing --------------------------------------------------

    /// The original title bar buttons, if they were imported: each as it
    /// is and as it is while pressed.
    fn button_image(&mut self, b: Btn, restore: bool, down: bool) -> Option<Image> {
        let name = match (b, restore) {
            (Btn::Min, _) => "min",
            (Btn::Max, false) => "max",
            (Btn::Max, true) => "restore",
            (Btn::Close, _) => "close",
        };
        let img = self.assets.get(&format!("button-{name}{}", if down { "-down" } else { "" }))?;
        (img.w <= TH && img.h <= TH).then_some(img)
    }

    /// A cell of the title bar: flat, its picture embossed on it.
    fn draw_button(&mut self, img: &mut Image, x: i32, y: i32, b: Btn, restore: bool, down: bool) {
        img.fill(x, y, TH, TH, GREY);
        if let Some(orig) = self.button_image(b, restore, down) {
            img.blit(&orig, x + (TH - orig.w) / 2, y + (TH - orig.h) / 2);
            return;
        }
        // Stand-ins for the original bitmaps: an outline lit from the upper
        // left, or from the lower right while it is held down.
        let (lit, dark) = if down { (SHADOW, WHITE) } else { (WHITE, SHADOW) };
        let d = i32::from(down);
        let (bx, by, s) = (x + 3 + d, y + 3 + d, TH - 6);
        img.bevel(bx, by, s, s, lit, dark);
        match (b, restore) {
            (Btn::Min, _) => {
                img.bevel(bx + s / 2 - 3, by + s / 2 - 3, 6, 6, dark, lit);
            }
            (Btn::Max, false) => {
                img.bevel(bx + 2, by + 2, s - 4, s - 4, dark, lit);
            }
            (Btn::Max, true) => {
                img.bevel(bx + 2, by + 4, s - 6, s - 6, dark, lit);
                img.hline(bx + 5, by + 2, s - 7, dark);
                img.vline(bx + s - 3, by + 2, s - 7, lit);
            }
            (Btn::Close, _) => {
                for i in 0..s - 6 {
                    img.set(bx + 3 + i, by + 3 + i, dark);
                    img.set(bx + 4 + i, by + 3 + i, lit);
                    img.set(bx + s - 5 - i, by + 3 + i, dark);
                    img.set(bx + s - 4 - i, by + 3 + i, lit);
                }
            }
        }
    }

    /// A title bar `w` wide at (`x`, `y`) of the image: the system menu's
    /// icon, the title, the buttons.
    #[allow(clippy::too_many_arguments)]
    fn paint_title(
        &mut self,
        img: &mut Image,
        x: i32,
        y: i32,
        w: i32,
        title: &str,
        active: bool,
        icon: Option<&Image>,
        buttons: &[Btn],
        restore: bool,
        pressed: Option<Btn>,
    ) {
        let mut left = x;
        if let Some(icon) = icon {
            img.fill(x, y, TH, TH, GREY);
            img.blit(icon, x + (TH - icon.w) / 2, y + (TH - icon.h) / 2);
            left += TH;
        }
        let mut right = x + w;
        for &b in buttons.iter().rev() {
            right -= TH;
            self.draw_button(img, right, y, b, restore, pressed == Some(b));
        }
        // The title itself: sunken and in the title colour on the active
        // window, flat on the others.
        let room = right - left;
        if active {
            img.fill(left, y, room, TH, TITLE_ACTIVE);
            img.bevel(left, y, room, TH, SHADOW, WHITE);
        } else {
            img.fill(left, y, room, TH, TITLE_INACTIVE);
        }
        let ink = if active { TITLE_ACTIVE_TEXT } else { TITLE_INACTIVE_TEXT };
        let title = self.bold.fit(title, (room - 16).max(0));
        img.text(&self.bold, left + 8, Self::baseline(&self.bold, y, TH), &title, ink);
    }

    fn draw_frame(&mut self, i: usize) -> Res<()> {
        let c = &self.clients[i];
        if !c.deco() || !c.visible() {
            return Ok(());
        }
        let (frame, fw, fh, top) = (c.frame, c.fw(), c.fh(), c.top());
        let active = self.focused == Some(c.win)
            || self
                .focused
                .and_then(|f| self.idx(f))
                .is_some_and(|f| self.clients[f].transient_for == Some(c.win));
        let (title, icon, buttons, restore, pressed) = (c.title.clone(), c.icon.clone(), c.buttons(), c.maximized, c.pressed);
        let mut img = Image::new(fw, top, GREY);
        paint_border(&mut img, 0, 0, fw, fh);
        self.paint_title(&mut img, BX, BY, fw - 2 * BX, &title, active, Some(&icon), buttons, restore, pressed);
        self.put(frame, &img, 0, 0)?;
        let mut img = Image::new(fw, BY, GREY);
        paint_border(&mut img, 0, BY - fh, fw, fh);
        self.put(frame, &img, 0, fh - BY)?;
        let side = fh - top - BY;
        if side > 0 {
            for x in [0, fw - BX] {
                let mut img = Image::new(BX, side, GREY);
                paint_border(&mut img, -x, -top, fw, fh);
                self.put(frame, &img, x, top)?;
            }
        }
        Ok(())
    }

    /// A window of our own: the frame of an active one around `img`.
    fn paint_own_frame(&mut self, img: &mut Image, title: &str) {
        let (w, h) = (img.w, img.h);
        paint_border(img, 0, 0, w, h);
        self.paint_title(img, BX, BY, w - 2 * BX, title, true, None, &[], false, None);
    }

    // ---- icons ----------------------------------------------------------

    fn object(&self, r: ObjRef) -> &Object {
        match r {
            ObjRef::Desk(i) => &self.cfg.objects[i],
            ObjRef::Tray(i) => &self.cfg.tray[i],
        }
    }

    /// Whether a window, by the instance and class of its WM_CLASS in
    /// lower case, is one of an object's. A window belongs to an object
    /// naming its instance before one naming only its class, so a web app
    /// can have its own object next to its browser's.
    fn belongs(&self, inst: &str, class: &str, o: &Object) -> bool {
        if o.classes.iter().any(|c| c == inst) {
            return true;
        }
        let mut all = self.cfg.objects.iter().chain(&self.cfg.tray);
        o.classes.iter().any(|c| c == class) && !all.any(|d| d.classes.iter().any(|c| c == inst))
    }

    fn object_windows(&self, r: ObjRef) -> Vec<Window> {
        let o = self.object(r);
        self.clients
            .iter()
            .filter(|c| self.belongs(&c.instance.to_lowercase(), &c.class.to_lowercase(), o))
            .map(|c| c.win)
            .collect()
    }

    fn in_use(&self, r: ObjRef) -> bool {
        self.launching.iter().any(|(l, _)| *l == r) || !self.object_windows(r).is_empty()
    }

    /// Stand-in used only when no icon is available at all: a small window.
    fn plain_icon(&self) -> Image {
        let mut img = Image::new(ICON, ICON, 0);
        let (m, s) = (ICON / 8, ICON - ICON / 4);
        img.fill(m, m, s, s, WHITE);
        img.bevel(m, m, s, s, BLACK, BLACK);
        img.fill(m + 1, m + 1, s - 2, ICON / 6, TITLE_ACTIVE);
        img.hline(m, m + 1 + ICON / 6, s, BLACK);
        img
    }

    /// The names of the original icons a window may wear, best first: its
    /// object's, then the one the configuration gives its class.
    fn icon_names(&self, inst: &str, class: &str) -> Vec<String> {
        let all = self.cfg.objects.iter().chain(&self.cfg.tray);
        let mut names: Vec<String> = all.filter(|o| self.belongs(inst, class, o)).map(|o| o.icon.clone()).collect();
        names.extend(self.cfg.icons.iter().filter(|(k, _)| k == class || k == inst).map(|(_, v)| v.clone()));
        names
    }

    /// The icon of a window's system menu: an original, else its own, else
    /// the original program icon.
    fn small_icon(&mut self, inst: &str, class: &str, net: Option<Image>) -> Image {
        for name in self.icon_names(inst, class) {
            if let Some(img) = self.assets.mini(&name) {
                return img;
            }
        }
        if let Some(img) = net {
            return fit(&img, MINI);
        }
        self.assets.mini("Program").unwrap_or_else(|| fit(&self.plain_icon(), MINI))
    }

    fn icon_for(&mut self, c: &Client) -> Image {
        self.small_icon(&c.instance.to_lowercase(), &c.class.to_lowercase(), c.net_icon.clone())
    }

    /// The same, at desktop size: for a minimized window.
    fn big_icon_for(&mut self, win: Window) -> Image {
        let Some(i) = self.idx(win) else { return self.plain_icon() };
        let c = &self.clients[i];
        let (inst, class, net) = (c.instance.to_lowercase(), c.class.to_lowercase(), c.net_icon.clone());
        for name in self.icon_names(&inst, &class) {
            if let Some(img) = self.assets.get(&name) {
                return fit(&img, ICON);
            }
        }
        net.or_else(|| self.assets.get("Program").map(|i| fit(&i, ICON))).unwrap_or_else(|| self.plain_icon())
    }

    /// Put the desktop's bitmap on the root window, at the screen's size.
    fn set_wallpaper(&mut self) -> Res<()> {
        self.wall = self
            .cfg
            .wallpaper
            .as_deref()
            .and_then(|name| config::wallpaper_path(&self.assets.dir, name))
            .and_then(|p| apps::load_png(&p))
            .filter(|img| img.w > 0 && img.h > 0)
            .map(|img| if (img.w, img.h) == (self.sw, self.sh) { img } else { img.scaled(self.sw, self.sh) });
        if self.wall_pix != NONE {
            self.conn.free_pixmap(self.wall_pix)?;
            self.wall_pix = NONE;
        }
        let aux = match &self.wall {
            Some(img) => {
                let pix = self.conn.generate_id()?;
                self.conn.create_pixmap(self.depth, pix, self.root, self.sw as u16, self.sh as u16)?;
                self.put(pix, img, 0, 0)?;
                self.wall_pix = pix;
                ChangeWindowAttributesAux::new().background_pixmap(pix)
            }
            None => ChangeWindowAttributesAux::new().background_pixel(px(self.cfg.background)),
        };
        self.conn.change_window_attributes(self.root, &aux)?;
        self.conn.clear_area(false, self.root, 0, 0, 0, 0)?;
        Ok(())
    }

    // ---- the desktop ----------------------------------------------------

    fn create_desktop(&mut self) -> Res<()> {
        for i in 0..self.cfg.objects.len() {
            let win = self.make_window(0, self.sh, CELL_W, CELL_H, self.cfg.background)?;
            self.desk.push(DeskIcon { win, kind: DeskKind::Object(i), x: 0, y: 0, placed: false, selected: false });
            self.conn.map_window(win)?;
        }
        self.layout_desktop()
    }

    /// Objects down the left edge, column after column; minimized windows
    /// along the bottom, from the left.
    fn layout_desktop(&mut self) -> Res<()> {
        let top = self.work_top() + 8;
        let per_col = ((self.sh - top - CELL_H) / CELL_H).max(1);
        let per_row = (self.sw / CELL_W).max(1);
        let (mut n, mut m) = (0, 0);
        for t in &mut self.desk {
            if t.placed {
                t.x = t.x.clamp(0, (self.sw - CELL_W).max(0));
                t.y = t.y.clamp(0, (self.sh - CELL_H).max(0));
            } else if matches!(t.kind, DeskKind::Object(_)) {
                (t.x, t.y) = (8 + n / per_col * CELL_W, top + n % per_col * CELL_H);
                n += 1;
            } else {
                (t.x, t.y) = (8 + m % per_row * CELL_W, self.sh - CELL_H * (1 + m / per_row));
                m += 1;
            }
            self.conn.configure_window(t.win, &ConfigureWindowAux::new().x(t.x).y(t.y))?;
        }
        Ok(())
    }

    /// Break a title in two lines, at a space where it can.
    fn wrap(&self, title: &str, max: i32) -> Vec<String> {
        if self.regular.width(title) <= max {
            return vec![title.to_string()];
        }
        let words: Vec<&str> = title.split(' ').collect();
        for k in (1..words.len()).rev() {
            let first = words[..k].join(" ");
            if self.regular.width(&first) <= max {
                return vec![first, self.regular.fit(&words[k..].join(" "), max)];
            }
        }
        vec![self.regular.fit(title, max)]
    }

    fn draw_desk_icon(&mut self, i: usize) -> Res<()> {
        let bg = self.cfg.background;
        let (win, kind, selected) = (self.desk[i].win, self.desk[i].kind.clone(), self.desk[i].selected);
        let (at_x, at_y) = (self.desk[i].x, self.desk[i].y);
        let (icon, title, in_use) = match kind {
            DeskKind::Object(o) => {
                let obj = self.cfg.objects[o].clone();
                let icon = self.assets.get(&obj.icon).map(|i| fit(&i, ICON)).unwrap_or_else(|| self.plain_icon());
                (icon, obj.title, self.in_use(ObjRef::Desk(o)))
            }
            DeskKind::Mini(w) => {
                let title = self.idx(w).map(|i| self.clients[i].title.clone()).unwrap_or_default();
                (self.big_icon_for(w), title, false)
            }
        };
        let mut img = Image::new(CELL_W, CELL_H, bg);
        if let Some(wall) = &self.wall {
            // The part of the desktop's bitmap the icon stands on.
            img.blit(wall, -at_x, -at_y);
        }
        let boxed = self.wall.is_some();
        let (ix, iy) = ((CELL_W - ICON) / 2, 4);
        if in_use {
            // In-use emphasis: the hatching behind an open object.
            for y in iy - 3..iy + ICON + 3 {
                for x in ix - 3..ix + ICON + 3 {
                    if (x + y) % 4 == 0 {
                        img.set(x, y, WHITE);
                    } else if (x + y) % 4 == 2 {
                        img.set(x, y, SHADOW);
                    }
                }
            }
        }
        // Light text on a dark desktop, dark on a light one.
        let luma = (bg >> 16 & 255) * 3 + (bg >> 8 & 255) * 6 + (bg & 255);
        let mut ink = if luma > 1280 && !boxed { BLACK } else { WHITE };
        let lines = self.wrap(&title, CELL_W - 6);
        let lh = self.regular.height();
        let tw = lines.iter().map(|l| self.regular.width(l)).max().unwrap_or(0);
        let text_box = ((CELL_W - tw) / 2 - 2, iy + ICON + 5, tw + 4, lines.len() as i32 * lh + 2);
        if selected {
            // Selection emphasis.
            img.fill(ix - 3, iy - 3, ICON + 6, ICON + 6, HILITE);
            img.fill(text_box.0, text_box.1, text_box.2, text_box.3, HILITE);
            ink = HILITE_TEXT;
        } else if boxed {
            img.fill(text_box.0, text_box.1, text_box.2, text_box.3, ICON_TEXT_BG);
        }
        img.blit(&icon, ix + (ICON - icon.w) / 2, iy + (ICON - icon.h) / 2);
        for (k, line) in lines.iter().enumerate() {
            let tw = self.regular.width(line);
            img.text(&self.regular, (CELL_W - tw) / 2, iy + ICON + 6 + k as i32 * lh + self.regular.ascent, line, ink);
        }
        self.put(win, &img, 0, 0)
    }

    fn select_icon(&mut self, sel: Option<usize>) -> Res<()> {
        for i in 0..self.desk.len() {
            let on = sel == Some(i);
            if self.desk[i].selected != on {
                self.desk[i].selected = on;
                self.draw_desk_icon(i)?;
            }
        }
        Ok(())
    }

    fn clear_launching(&mut self) {
        let done: Vec<ObjRef> =
            self.launching.iter().map(|(r, _)| *r).filter(|r| !self.object_windows(*r).is_empty()).collect();
        self.launching.retain(|(r, _)| !done.contains(r));
    }

    /// Bring the desktop's icons and the WarpCenter in line with the
    /// windows there are.
    fn sync(&mut self) -> Res<()> {
        let want: Vec<Window> = self.clients.iter().filter(|c| c.mini && c.decorated).map(|c| c.win).collect();
        let mut k = 0;
        while k < self.desk.len() {
            match self.desk[k].kind {
                DeskKind::Mini(w) if !want.contains(&w) => {
                    let t = self.desk.remove(k);
                    self.conn.destroy_window(t.win)?;
                    if let Drag::Icon { .. } = self.drag {
                        self.drag = Drag::None;
                    }
                }
                _ => k += 1,
            }
        }
        for w in want {
            if !self.desk.iter().any(|t| t.kind == DeskKind::Mini(w)) {
                let win = self.make_window(0, self.sh, CELL_W, CELL_H, self.cfg.background)?;
                self.desk.push(DeskIcon { win, kind: DeskKind::Mini(w), x: 0, y: 0, placed: false, selected: false });
                self.conn.map_window(win)?;
            }
        }
        self.layout_desktop()?;
        for i in 0..self.desk.len() {
            self.draw_desk_icon(i)?;
        }
        self.draw_warpcenter()?;
        let list: Vec<Window> = self.clients.iter().map(|c| c.win).collect();
        self.conn.change_property32(PropMode::REPLACE, self.root, self.atoms._NET_CLIENT_LIST, AtomEnum::WINDOW, &list)?;
        self.restack()
    }

    /// Open an object: start its program, or bring its windows forward.
    fn open_object(&mut self, r: ObjRef) -> Res<()> {
        let command = self.object(r).command.clone();
        match command.as_str() {
            "@programs" => return self.toggle_list(ListKind::Programs),
            "@windows" => return self.toggle_list(ListKind::Windows),
            "@shutdown" => return self.open_panel(),
            c if c.starts_with('@') => return Ok(()),
            _ => {}
        }
        let wins = self.object_windows(r);
        if !wins.is_empty() {
            return self.activate(&wins);
        }
        if !self.launching.iter().any(|(l, _)| *l == r) {
            spawn(&command);
            self.launching.push((r, Instant::now()));
            self.sync()?;
        }
        Ok(())
    }

    // ---- the WarpCenter -------------------------------------------------

    fn create_warpcenter(&mut self) -> Res<()> {
        if !self.cfg.warpcenter {
            return Ok(());
        }
        let win = self.make_window(0, 0, self.sw, WC_H, GREY)?;
        self.conn.map_window(win)?;
        self.wc = Some(WarpCenter { win, pressed: None, clock: clock_text() });
        Ok(())
    }

    /// What is on the bar and where: (x, width, item).
    fn wc_layout(&mut self) -> Vec<(i32, i32, WcItem)> {
        let Some(wc) = &self.wc else { return Vec::new() };
        let clock_w = self.regular.width(&wc.clock) + 16;
        let warp_w = match self.assets.get("warpcenter") {
            Some(logo) if logo.h <= WC_H - 4 => logo.w + 10,
            _ => self.bold.width("OS/2 Warp") + 16,
        };
        // As in Warp 4: a grey pixel above and left of everything, the
        // buttons of a group side by side, one grey pixel between groups.
        let mut out = vec![(1, warp_w, WcItem::Warp)];
        let mut x = 1 + warp_w + 1;
        for it in [WcItem::Windows, WcItem::ShutDown] {
            out.push((x, WC_BTN, it));
            x += WC_BTN;
        }
        x += 1;
        let clock_x = self.sw - 1 - clock_w;
        for k in 0..self.cfg.tray.len() {
            if x + WC_BTN > clock_x - 1 {
                break;
            }
            out.push((x, WC_BTN, WcItem::Tray(k)));
            x += WC_BTN;
        }
        out.push((clock_x, clock_w, WcItem::Clock));
        out
    }

    fn wc_hit(&mut self, ex: i32, ey: i32) -> Option<WcItem> {
        if !(0..WC_H).contains(&ey) {
            return None;
        }
        self.wc_layout().into_iter().find(|(x, w, _)| ex >= *x && ex < x + w).map(|(_, _, it)| it).filter(|it| *it != WcItem::Clock)
    }

    fn draw_warpcenter(&mut self) -> Res<()> {
        let Some(wc) = &self.wc else { return Ok(()) };
        let (win, pressed, clock) = (wc.win, wc.pressed, wc.clock.clone());
        let mut img = Image::new(self.sw, WC_H, GREY);
        for (x, w, it) in self.wc_layout() {
            let down = pressed == Some(it);
            let d = i32::from(down);
            let sunk = down || matches!(it, WcItem::Tray(k) if self.in_use(ObjRef::Tray(k)));
            wc_button(&mut img, x, w, sunk);
            match it {
                WcItem::Clock => {
                    let tw = self.regular.width(&clock);
                    img.text(&self.regular, x + (w - tw) / 2, Self::baseline(&self.regular, 1, WC_H - 1), &clock, BLACK);
                }
                WcItem::Warp => match self.assets.get("warpcenter") {
                    Some(logo) if logo.h <= WC_H - 4 => img.blit(&logo, x + 5 + d, wc_icon_y(logo.h) + d),
                    _ => {
                        let y = Self::baseline(&self.bold, 1 + d, WC_H - 1);
                        img.text(&self.bold, x + 8 + d, y, "OS/2 Warp", TITLE_ACTIVE);
                    }
                },
                WcItem::Windows | WcItem::ShutDown => {
                    let name = if it == WcItem::Windows { "warpcenter-windows" } else { "warpcenter-shutdown" };
                    let (cx, cy) = (x + (w - MINI) / 2 + d, wc_icon_y(MINI) + d);
                    if let Some(icon) = self.assets.get(name).map(|i| fit(&i, MINI)) {
                        img.blit(&icon, cx + (MINI - icon.w) / 2, cy + (MINI - icon.h) / 2);
                    } else if it == WcItem::Windows {
                        // Two windows, one over the other.
                        for (ox, oy) in [(2, 2), (7, 7)] {
                            img.fill(cx + ox, cy + oy, 11, 10, WHITE);
                            img.bevel(cx + ox, cy + oy, 11, 10, BLACK, BLACK);
                            img.fill(cx + ox + 1, cy + oy + 1, 9, 2, TITLE_ACTIVE);
                        }
                    } else {
                        // A screen going dark.
                        img.fill(cx + 3, cy + 3, 14, 11, BLACK);
                        img.bevel(cx + 2, cy + 2, 16, 13, SHADOW, WHITE);
                        img.fill(cx + 7, cy + 15, 6, 2, SHADOW);
                        img.hline(cx + 5, cy + 17, 10, BLACK);
                    }
                }
                WcItem::Tray(k) => {
                    let name = self.cfg.tray[k].icon.clone();
                    let icon = self.assets.mini(&name).unwrap_or_else(|| fit(&self.plain_icon(), MINI));
                    img.blit(&icon, x + (w - icon.w) / 2 + d, wc_icon_y(icon.h) + d);
                }
            }
        }
        self.put(win, &img, 0, 0)
    }

    fn wc_fire(&mut self, it: WcItem) -> Res<()> {
        match it {
            WcItem::Warp if self.list_closed != Some(ListKind::Programs) => self.toggle_list(ListKind::Programs),
            WcItem::Windows if self.list_closed != Some(ListKind::Windows) => self.toggle_list(ListKind::Windows),
            WcItem::ShutDown => self.open_panel(),
            WcItem::Tray(k) => self.open_object(ObjRef::Tray(k)),
            _ => Ok(()),
        }
    }

    // ---- the lists ------------------------------------------------------

    fn toggle_list(&mut self, kind: ListKind) -> Res<()> {
        let was = self.list.as_ref().map(|l| l.kind);
        self.close_list()?;
        if was == Some(kind) {
            return Ok(());
        }
        self.close_menu()?;
        let (apps, wins) = match kind {
            ListKind::Programs => (apps::load_apps(), Vec::new()),
            ListKind::Windows => {
                // Front to back, as the Window List has them.
                let wins = self
                    .clients
                    .iter()
                    .rev()
                    .filter(|c| c.decorated)
                    .map(|c| (c.win, if c.title.is_empty() { c.class.clone() } else { c.title.clone() }))
                    .collect();
                (Vec::new(), wins)
            }
        };
        let n = apps.len().max(wins.len()) as i32;
        let top = self.work_top();
        let mut l = ListPanel {
            win: NONE,
            kind,
            w: LIST_W,
            h: 0,
            rows: 0,
            apps,
            wins,
            shown: (0..n as usize).collect(),
            query: String::new(),
            sel: 0,
            scroll: 0,
            icons: HashMap::new(),
        };
        let room = (self.sh - top - l.top() - 8 - BY) / LIST_ROW;
        let rows = match kind {
            ListKind::Programs => room.clamp(3, 16),
            ListKind::Windows => n.clamp(4, room.clamp(4, 16)),
        };
        (l.rows, l.h) = (rows as usize, l.top() + rows * LIST_ROW + 8 + BY);
        let (x, y) = match kind {
            ListKind::Programs if self.wc.is_some() => (0, top),
            _ => ((self.sw - l.w) / 2, top + (self.sh - top - l.h) / 3),
        };
        l.win = self.make_window(x, y, l.w, l.h, GREY)?;
        self.conn.map_window(l.win)?;
        self.conn.grab_keyboard(false, l.win, CURRENT_TIME, GrabMode::ASYNC, GrabMode::ASYNC)?;
        self.list = Some(l);
        self.restack()?;
        self.draw_list()
    }

    fn close_list(&mut self) -> Res<()> {
        if let Some(l) = self.list.take() {
            self.conn.ungrab_keyboard(CURRENT_TIME)?;
            self.conn.destroy_window(l.win)?;
        }
        Ok(())
    }

    /// The original icon for a program when the configuration names one,
    /// else the program's own, else the original program icon.
    fn launch_icon(&mut self, app: &App) -> Image {
        let prog = apps::program(&app.exec).to_lowercase();
        let class = app.wm_class.to_lowercase();
        let all = self.cfg.objects.iter().chain(&self.cfg.tray);
        let object = all.clone().find(|d| apps::program(&d.command).to_lowercase() == prog && !d.command.contains("--app="));
        let mapped = self.cfg.icons.iter().find(|(c, _)| *c == prog || (!class.is_empty() && *c == class));
        let named = object.map(|d| d.icon.clone()).or(mapped.map(|(_, i)| i.clone()));
        if let Some(img) = named.and_then(|n| self.assets.mini(&n)) {
            return img;
        }
        if let Some(img) = apps::theme_icon(&app.icon) {
            return fit(&img, MINI);
        }
        self.assets.mini("Program").unwrap_or_else(|| fit(&self.plain_icon(), MINI))
    }

    fn draw_list(&mut self) -> Res<()> {
        let Some(mut l) = self.list.take() else { return Ok(()) };
        let (w, h) = (l.w, l.h);
        let mut img = Image::new(w, h, GREY);
        self.paint_own_frame(&mut img, if l.kind == ListKind::Programs { "Programs" } else { "Window List" });
        let (ascent, line) = (self.regular.ascent, self.regular.height());
        let font_y = move |y: i32, hh: i32| y + (hh - line) / 2 + ascent;

        if l.kind == ListKind::Programs {
            // The entry field.
            let (fx, fy, fw, fh) = (BX + 8, BY + TH + 8, w - 2 * BX - 16, 24);
            img.fill(fx, fy, fw, fh, WHITE);
            img.bevel(fx, fy, fw, fh, SHADOW, WHITE);
            img.bevel(fx + 1, fy + 1, fw - 2, fh - 2, BLACK, GREY);
            if l.query.is_empty() {
                img.text(&self.regular, fx + 9, font_y(fy, fh), "Type to search", SHADOW);
                img.vline(fx + 5, fy + 5, fh - 10, BLACK);
            } else {
                // Keep the end of a long search in view.
                let mut text: &str = &l.query;
                while self.regular.width(text) > fw - 16 {
                    let mut it = text.chars();
                    it.next();
                    text = it.as_str();
                }
                let tw = img.text(&self.regular, fx + 6, font_y(fy, fh), text, BLACK);
                img.vline(fx + 7 + tw, fy + 5, fh - 10, BLACK);
            }
        }

        // The list box.
        let (lx, ly, lw) = (BX + 8, l.top(), w - 2 * BX - 16);
        let lh = l.rows as i32 * LIST_ROW;
        img.fill(lx, ly, lw, lh, WHITE);
        img.bevel(lx - 1, ly - 1, lw + 2, lh + 2, SHADOW, WHITE);
        img.bevel(lx - 2, ly - 2, lw + 4, lh + 4, SHADOW, WHITE);
        let more = l.shown.len() > l.rows;
        let text_w = lw - 34 - if more { 12 } else { 0 };
        for row in 0..l.rows {
            let Some(&a) = l.shown.get(l.scroll + row) else { break };
            let y = ly + row as i32 * LIST_ROW;
            let on = l.scroll + row == l.sel;
            if on {
                img.fill(lx, y, lw, LIST_ROW, HILITE);
            }
            if !l.icons.contains_key(&a) {
                let icon = match l.kind {
                    ListKind::Programs => self.launch_icon(&l.apps[a]),
                    ListKind::Windows => self.idx(l.wins[a].0).map(|i| self.clients[i].icon.clone()).unwrap_or_else(|| self.plain_icon()),
                };
                l.icons.insert(a, fit(&icon, MINI));
            }
            let icon = &l.icons[&a];
            img.blit(icon, lx + 4 + (MINI - icon.w) / 2, y + (LIST_ROW - icon.h) / 2);
            let label = match l.kind {
                ListKind::Programs => &l.apps[a].name,
                ListKind::Windows => &l.wins[a].1,
            };
            let name = self.regular.fit(label, text_w);
            img.text(&self.regular, lx + 30, font_y(y, LIST_ROW), &name, if on { HILITE_TEXT } else { BLACK });
        }
        if l.shown.is_empty() {
            let q = l.query.trim();
            if l.kind == ListKind::Windows {
                img.text(&self.regular, lx + 8, font_y(ly, LIST_ROW), "No windows are open", SHADOW);
            } else if q.is_empty() {
                img.text(&self.regular, lx + 8, font_y(ly, LIST_ROW), "No programs found", SHADOW);
            } else {
                img.fill(lx, ly, lw, LIST_ROW, HILITE);
                let line = self.regular.fit(&format!("Run command: {q}"), lw - 16);
                img.text(&self.regular, lx + 8, font_y(ly, LIST_ROW), &line, HILITE_TEXT);
            }
        }
        if more {
            // How far down the list the view is.
            let (n, rows) = (l.shown.len() as i32, l.rows as i32);
            let kh = (lh * rows / n).max(14);
            let ky = ly + (lh - kh) * l.scroll as i32 / (n - rows);
            img.fill(lx + lw - 10, ly, 10, lh, SHADOW);
            button_face(&mut img, lx + lw - 10, ky, 10, kh, false);
        }
        let win = l.win;
        self.list = Some(l);
        self.put(win, &img, 0, 0)
    }

    /// Choose a row, scrolling it into view.
    fn list_select(&mut self, sel: i64) -> Res<()> {
        let Some(l) = self.list.as_mut() else { return Ok(()) };
        let last = l.shown.len().saturating_sub(1);
        l.sel = sel.clamp(0, last as i64) as usize;
        if l.sel < l.scroll {
            l.scroll = l.sel;
        } else if l.sel >= l.scroll + l.rows {
            l.scroll = l.sel + 1 - l.rows;
        }
        self.draw_list()
    }

    fn list_search(&mut self) -> Res<()> {
        let Some(l) = self.list.as_mut() else { return Ok(()) };
        if l.kind == ListKind::Programs {
            let mut hits: Vec<(u32, usize)> =
                l.apps.iter().enumerate().filter_map(|(i, a)| apps::rank(a, &l.query).map(|r| (r, i))).collect();
            hits.sort();
            l.shown = hits.into_iter().map(|(_, i)| i).collect();
        }
        (l.sel, l.scroll) = (0, 0);
        self.draw_list()
    }

    /// Start the chosen program, or, when nothing answers the search, run
    /// what was typed as a command; switch to the chosen window.
    fn list_run(&mut self) -> Res<()> {
        let Some(mut l) = self.list.take() else { return Ok(()) };
        let picked = l.shown.get(l.sel).copied();
        let query = l.query.trim().to_string();
        self.conn.ungrab_keyboard(CURRENT_TIME)?;
        self.conn.destroy_window(l.win)?;
        match (l.kind, picked) {
            (ListKind::Windows, Some(i)) => self.activate(&[l.wins[i].0]),
            (ListKind::Programs, Some(i)) => {
                let app = l.apps.swap_remove(i);
                self.launch_app(&app)
            }
            (ListKind::Programs, None) if !query.is_empty() => {
                spawn(&query);
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn launch_app(&mut self, app: &App) -> Res<()> {
        let mut cmd = apps::command_line(&app.exec);
        if app.terminal {
            match config::in_default_terminal(&cmd) {
                Some(c) => cmd = c,
                None => {
                    eprintln!("warpwm: no terminal to run `{cmd}` in");
                    return Ok(());
                }
            }
        }
        spawn(&cmd);
        Ok(())
    }

    fn list_press(&mut self, button: u8, ey: i32) -> Res<()> {
        let Some(l) = self.list.as_mut() else { return Ok(()) };
        let top = l.top();
        match button {
            4 | 5 => {
                let max = l.shown.len().saturating_sub(l.rows);
                l.scroll = if button == 4 { l.scroll.saturating_sub(3) } else { (l.scroll + 3).min(max) };
                l.sel = l.sel.clamp(l.scroll, l.scroll + l.rows - 1).min(l.shown.len().saturating_sub(1));
                self.draw_list()
            }
            1 if ey >= top => {
                let row = l.scroll + ((ey - top) / LIST_ROW) as usize;
                if row < l.shown.len() && row < l.scroll + l.rows {
                    l.sel = row;
                    return self.list_run();
                }
                if l.shown.is_empty() && ey < top + LIST_ROW {
                    return self.list_run();
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn list_key(&mut self, e: KeyPressEvent) -> Res<()> {
        let sym = self.keysym(&e);
        let state = u16::from(e.state);
        let Some(l) = self.list.as_mut() else { return Ok(()) };
        let (sel, page, kind) = (l.sel as i64, l.rows as i64, l.kind);
        if state & 4 != 0 {
            return match sym {
                // Ctrl+Esc, which brings the Window List up, puts it away.
                0xff1b => self.close_list(),
                // Control-U empties the field.
                0x75 | 0x55 => {
                    l.query.clear();
                    self.list_search()
                }
                _ => Ok(()),
            };
        }
        if self.cmd_mask != 0 && state & self.cmd_mask != 0 {
            // The key that opened it closes it again.
            return if sym == 0x20 { self.close_list() } else { Ok(()) };
        }
        match sym {
            0xff1b => self.close_list(),
            0xff0d | 0xff8d => self.list_run(),
            0xff52 => self.list_select(sel - 1),
            0xff54 | 0xff09 => self.list_select(sel + 1),
            0xff55 => self.list_select(sel - page),
            0xff56 => self.list_select(sel + page),
            0xff50 => self.list_select(0),
            0xff57 => self.list_select(i64::MAX),
            0xffff if kind == ListKind::Windows => {
                // Delete closes the chosen window.
                let win = l.shown.get(l.sel).map(|&i| l.wins[i].0);
                self.close_list()?;
                match win {
                    Some(w) => self.close(w),
                    None => Ok(()),
                }
            }
            0xff08 if kind == ListKind::Programs => {
                l.query.pop();
                self.list_search()
            }
            _ if kind == ListKind::Programs => {
                let ch = match sym {
                    0x20..=0x7e | 0xa0..=0xff => char::from_u32(sym),
                    0xffb0..=0xffb9 => char::from_u32(sym - 0xffb0 + 0x30),
                    s if s & 0xff00_0000 == 0x0100_0000 => char::from_u32(s & 0x00ff_ffff),
                    _ => None,
                };
                match ch {
                    Some(c) if l.query.chars().count() < 64 => {
                        l.query.push(c);
                        self.list_search()
                    }
                    _ => Ok(()),
                }
            }
            _ => Ok(()),
        }
    }

    // ---- window operations ----------------------------------------------

    fn close(&self, win: Window) -> Res<()> {
        let Some(i) = self.idx(win) else { return Ok(()) };
        if self.clients[i].wm_delete {
            let ev = ClientMessageEvent::new(
                32,
                win,
                self.atoms.WM_PROTOCOLS,
                [self.atoms.WM_DELETE_WINDOW, CURRENT_TIME, 0, 0, 0],
            );
            self.conn.send_event(false, win, EventMask::NO_EVENT, ev)?;
        } else {
            self.conn.kill_client(win)?;
        }
        Ok(())
    }

    fn show(&mut self, i: usize, visible: bool) -> Res<()> {
        let (win, frame) = (self.clients[i].win, self.clients[i].frame);
        if visible {
            self.conn.map_window(frame)?;
        } else {
            self.conn.unmap_window(frame)?;
        }
        self.set_wm_state(win)
    }

    fn minimize(&mut self, win: Window) -> Res<()> {
        let Some(i) = self.idx(win) else { return Ok(()) };
        if self.clients[i].panel || self.clients[i].mini {
            return Ok(());
        }
        self.clients[i].mini = true;
        self.show(i, false)?;
        if self.focused == Some(win) {
            self.focus_top()?;
        }
        self.sync()
    }

    fn unminimize(&mut self, win: Window) -> Res<()> {
        let Some(i) = self.idx(win) else { return Ok(()) };
        self.clients[i].mini = false;
        self.show(i, true)?;
        self.focus(Some(win))?;
        self.sync()?;
        if let Some(i) = self.idx(win) {
            self.draw_frame(i)?;
        }
        Ok(())
    }

    /// Bring the frontmost of some windows forward, out of its icon if
    /// all of them are minimized.
    fn activate(&mut self, wins: &[Window]) -> Res<()> {
        let shown = self.clients.iter().rev().find(|c| wins.contains(&c.win) && c.visible()).map(|c| c.win);
        match shown {
            Some(w) => self.focus(Some(w)),
            None => match self.clients.iter().rev().find(|c| wins.contains(&c.win)).map(|c| c.win) {
                Some(w) => self.unminimize(w),
                None => Ok(()),
            },
        }
    }

    fn do_action(&mut self, action: Action, target: Option<Window>) -> Res<()> {
        let client = target.and_then(|w| self.idx(w));
        match action {
            Action::Minimize => {
                if let Some(w) = target {
                    self.minimize(w)?;
                }
            }
            Action::Close => {
                if let Some(w) = target {
                    self.close(w)?;
                }
            }
            Action::Maximize => {
                if let Some(w) = target {
                    self.set_maximized(w, true)?;
                }
            }
            Action::Restore => {
                if let Some(i) = client {
                    let (win, c) = (self.clients[i].win, &self.clients[i]);
                    if c.mini {
                        self.unminimize(win)?;
                    } else if c.fullscreen {
                        self.set_fullscreen(win, false)?;
                    } else {
                        self.set_maximized(win, false)?;
                    }
                }
            }
            Action::FullScreen => {
                // Whatever the program itself offers: the window is given
                // the whole screen, over the WarpCenter, and back.
                if let Some(i) = client {
                    let (win, on) = (self.clients[i].win, !self.clients[i].fullscreen);
                    self.set_fullscreen(win, on)?;
                }
            }
            Action::NextWindow => {
                // The one furthest back comes to the front.
                let next = self.clients.iter().find(|c| c.visible() && c.decorated && c.transient_for.is_none()).map(|c| c.win);
                if next.is_some() && next != self.focused {
                    self.focus(next)?;
                }
            }
            Action::Cascade => {
                let top = self.work_top();
                let wins: Vec<Window> =
                    self.clients.iter().filter(|c| c.visible() && c.deco() && !c.panel && !c.maximized).map(|c| c.win).collect();
                for (n, w) in wins.iter().enumerate() {
                    let i = self.idx(*w).unwrap();
                    self.clients[i].x = CELL_W + 24 + (n as i32 % 10) * (TH + 4);
                    self.clients[i].y = top + 24 + (n as i32 % 10) * (TH + 4);
                    self.apply_geometry(*w)?;
                }
                if let Some(w) = wins.last() {
                    self.focus(Some(*w))?;
                }
            }
            Action::WindowList => self.toggle_list(ListKind::Windows)?,
            Action::Programs => self.toggle_list(ListKind::Programs)?,
            Action::ShutDown => self.open_panel()?,
            Action::Open(r) => self.open_object(r)?,
        }
        Ok(())
    }

    // ---- pop-up menus ---------------------------------------------------

    fn item_h(&self) -> i32 {
        self.bold.height() + 6
    }

    /// Height of a run of items, separators being thin.
    fn items_h(&self, items: &[MenuItem]) -> i32 {
        items.iter().map(|it| if it.label.is_empty() { 6 } else { self.item_h() }).sum()
    }

    fn menu_size(&self, items: &[MenuItem]) -> (i32, i32) {
        let mut w = 60;
        for it in items {
            let extra = if !it.sub.is_empty() {
                20
            } else if !it.key.is_empty() {
                self.bold.width(it.key) + 24
            } else {
                0
            };
            w = w.max(self.bold.width(&it.label) + 24 + extra);
        }
        (w + 6, self.items_h(items) + 6)
    }

    /// The system menu of a window.
    fn system_menu(&self, win: Window) -> Vec<MenuItem> {
        let Some(c) = self.idx(win).map(|i| &self.clients[i]) else { return Vec::new() };
        let mut items = vec![
            item("Restore", "Alt+F5", Action::Restore),
            item("Minimize", "Alt+F9", Action::Minimize),
            item("Maximize", "Alt+F10", Action::Maximize),
            item("Full screen", "Alt+Home", Action::FullScreen),
            separator(),
            item("Close", "Alt+F4", Action::Close),
            separator(),
            item("Window list", "Ctrl+Esc", Action::WindowList),
        ];
        items[0].enabled = c.mini || c.maximized || c.fullscreen;
        items[1].enabled = !c.panel && !c.mini;
        items[2].enabled = !c.panel && c.resizable() && !c.maximized;
        if !self.cfg.pm_keys {
            for it in &mut items {
                it.key = "";
            }
        }
        items
    }

    fn desktop_menu(&self) -> Vec<MenuItem> {
        let mut open: Vec<MenuItem> = Vec::new();
        for (i, o) in self.cfg.objects.iter().enumerate() {
            if !o.command.starts_with('@') {
                open.push(item(&o.title, "", Action::Open(ObjRef::Desk(i))));
            }
        }
        let mut items = vec![item("Programs", "", Action::Programs)];
        if !open.is_empty() {
            items.push(MenuItem { label: "Open".to_string(), key: "", action: None, enabled: true, sub: open });
        }
        items.extend([
            item("Window list", if self.cfg.pm_keys { "Ctrl+Esc" } else { "" }, Action::WindowList),
            separator(),
            item("Cascade", "", Action::Cascade),
            separator(),
            item("Shut down...", "", Action::ShutDown),
        ]);
        items
    }

    fn open_menu(&mut self, items: Vec<MenuItem>, x: i32, y: i32, target: Option<Window>, time: u32) -> Res<()> {
        self.close_menu()?;
        self.close_list()?;
        if items.is_empty() {
            return Ok(());
        }
        let (w, h) = self.menu_size(&items);
        let (x, y) = (x.min(self.sw - w).max(0), y.min(self.sh - h).max(0));
        let win = self.make_window(x, y, w, h, GREY)?;
        self.conn.map_window(win)?;
        let mask = EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION;
        self.conn.grab_pointer(false, self.root, mask, GrabMode::ASYNC, GrabMode::ASYNC, NONE, self.arrow, time)?;
        // Esc puts a menu away.
        self.conn.grab_keyboard(false, win, CURRENT_TIME, GrabMode::ASYNC, GrabMode::ASYNC)?;
        self.menu = Some(Menu { items, levels: vec![Level { win, x, y, w, h, path: Vec::new(), hl: None }], target, armed: false });
        self.drag = Drag::None;
        self.restack()?;
        self.draw_menu()
    }

    fn close_menu(&mut self) -> Res<()> {
        if let Some(m) = self.menu.take() {
            for l in m.levels {
                self.conn.destroy_window(l.win)?;
            }
            self.conn.ungrab_pointer(CURRENT_TIME)?;
            self.conn.ungrab_keyboard(CURRENT_TIME)?;
        }
        Ok(())
    }

    /// The item of level `l` whose submenu is showing.
    fn open_child(m: &Menu, l: usize) -> Option<usize> {
        m.levels.get(l + 1).and_then(|n| n.path.last().copied())
    }

    /// Close every submenu below level `l`, then open item `k`'s, if any.
    fn open_at(&mut self, l: usize, k: Option<usize>) -> Res<()> {
        let Some(mut m) = self.menu.take() else { return Ok(()) };
        while m.levels.len() > l + 1 {
            let lv = m.levels.pop().unwrap();
            self.conn.destroy_window(lv.win)?;
        }
        if let Some(k) = k {
            let mut path = m.levels[l].path.clone();
            path.push(k);
            let sub = items_at(&m.items, &path);
            if !sub.is_empty() {
                let (w, h) = self.menu_size(sub);
                let p = &m.levels[l];
                let above = self.items_h(&items_at(&m.items, &p.path)[..k]);
                let x = if p.x + p.w - 3 + w <= self.sw { p.x + p.w - 3 } else { (p.x - w + 3).max(0) };
                let y = (p.y + above).min(self.sh - h).max(0);
                let win = self.make_window(x, y, w, h, GREY)?;
                self.conn.map_window(win)?;
                m.levels.push(Level { win, x, y, w, h, path, hl: None });
            }
        }
        self.menu = Some(m);
        self.restack()
    }

    fn render_menu(&self, items: &[MenuItem], w: i32, h: i32, hl: Option<usize>) -> Image {
        let mut img = Image::new(w, h, GREY);
        img.bevel(0, 0, w, h, GREY, BLACK);
        img.bevel(1, 1, w - 2, h - 2, WHITE, SHADOW);
        let ih = self.item_h();
        let mut y = 3;
        for (i, it) in items.iter().enumerate() {
            if it.label.is_empty() {
                img.hline(4, y + 2, w - 8, SHADOW);
                img.hline(4, y + 3, w - 8, WHITE);
                y += 6;
                continue;
            }
            let on = hl == Some(i) && it.enabled;
            let ink = if on { HILITE_TEXT } else if it.enabled { BLACK } else { SHADOW };
            if on {
                img.fill(3, y, w - 6, ih, MENU_HILITE);
            }
            let base = Self::baseline(&self.bold, y, ih);
            if !it.enabled {
                // Unavailable choices are embossed.
                img.text(&self.bold, 13, base + 1, &it.label, WHITE);
            }
            img.text(&self.bold, 12, base, &it.label, ink);
            if !it.sub.is_empty() {
                // Submenu arrow.
                let (ax, ay) = (w - 14, y + ih / 2 - 4);
                for k in 0..5 {
                    img.vline(ax + k, ay + k, 9 - 2 * k, ink);
                }
            } else if !it.key.is_empty() {
                img.text(&self.bold, w - 12 - self.bold.width(it.key), base, it.key, ink);
            }
            y += ih;
        }
        img
    }

    fn draw_menu(&self) -> Res<()> {
        let Some(m) = &self.menu else { return Ok(()) };
        for (l, lv) in m.levels.iter().enumerate() {
            let items = items_at(&m.items, &lv.path);
            let hl = lv.hl.or(Self::open_child(m, l));
            self.put(lv.win, &self.render_menu(items, lv.w, lv.h, hl), 0, 0)?;
        }
        Ok(())
    }

    /// Which menu item is under a root position: (level, index).
    fn menu_hit(&self, rx: i32, ry: i32) -> Option<(usize, usize)> {
        let m = self.menu.as_ref()?;
        m.levels.iter().enumerate().rev().find_map(|(l, lv)| {
            if rx < lv.x || rx >= lv.x + lv.w || ry < lv.y || ry >= lv.y + lv.h {
                return None;
            }
            let mut y = lv.y + 3;
            for (k, it) in items_at(&m.items, &lv.path).iter().enumerate() {
                let ih = if it.label.is_empty() { 6 } else { self.item_h() };
                if ry >= y && ry < y + ih {
                    return (!it.label.is_empty()).then_some((l, k));
                }
                y += ih;
            }
            None
        })
    }

    /// Whether a root position is on the menu at all.
    fn menu_covers(&self, rx: i32, ry: i32) -> bool {
        self.menu
            .as_ref()
            .is_some_and(|m| m.levels.iter().any(|lv| rx >= lv.x && rx < lv.x + lv.w && ry >= lv.y && ry < lv.y + lv.h))
    }

    fn menu_track(&mut self, rx: i32, ry: i32) -> Res<()> {
        let hit = self.menu_hit(rx, ry);
        let Some(m) = self.menu.as_mut() else { return Ok(()) };
        let before: Vec<Option<usize>> = m.levels.iter().map(|l| l.hl).collect();
        for lv in &mut m.levels {
            lv.hl = None;
        }
        let mut open = None;
        if let Some((l, k)) = hit {
            m.levels[l].hl = Some(k);
            let it = &items_at(&m.items, &m.levels[l].path)[k];
            if Self::open_child(m, l) != Some(k) {
                // Moving to another item of a level puts its submenus away.
                open = Some((l, (!it.sub.is_empty() && it.enabled).then_some(k)));
            }
        }
        if let Some((l, k)) = open {
            if k.is_some() || self.menu.as_ref().is_some_and(|m| m.levels.len() > l + 1) {
                self.open_at(l, k)?;
                return self.draw_menu();
            }
        }
        let after: Vec<Option<usize>> = self.menu.as_ref().map(|m| m.levels.iter().map(|l| l.hl).collect()).unwrap_or_default();
        if before != after {
            self.draw_menu()?;
        }
        Ok(())
    }

    /// The button came up over the menu: do the item under it.
    fn menu_release(&mut self, rx: i32, ry: i32) -> Res<()> {
        let hit = self.menu_hit(rx, ry);
        let covers = self.menu_covers(rx, ry);
        let Some(m) = self.menu.as_mut() else { return Ok(()) };
        let Some((l, k)) = hit else {
            // Let go beside the menu: the click that brought it up leaves
            // it there, a later one puts it away.
            if m.armed && !covers {
                return self.close_menu();
            }
            m.armed = true;
            return Ok(());
        };
        m.armed = true;
        let it = items_at(&m.items, &m.levels[l].path)[k].clone();
        if !it.enabled || !it.sub.is_empty() {
            return Ok(());
        }
        let target = m.target;
        self.close_menu()?;
        match it.action {
            Some(a) => self.do_action(a, target),
            None => Ok(()),
        }
    }

    // ---- the shut down message box --------------------------------------

    const PANEL_BUTTONS: [&'static str; 2] = ["OK", "Cancel"];

    fn open_panel(&mut self) -> Res<()> {
        if self.panel.is_some() {
            return Ok(());
        }
        self.close_list()?;
        self.close_menu()?;
        let (w, h) = (380, BY + TH + 112);
        let win = self.make_window((self.sw - w) / 2, (self.sh - h) / 3, w, h, GREY)?;
        self.conn.map_window(win)?;
        self.panel = Some(Panel { win, w, h, pressed: None });
        self.restack()?;
        self.draw_panel()
    }

    /// Where a button of the message box is: x, y, width, height.
    fn panel_button(p: &Panel, i: usize) -> (i32, i32, i32, i32) {
        (BX + 16 + i as i32 * 92, p.h - BY - 40, 80, 28)
    }

    fn draw_panel(&mut self) -> Res<()> {
        let Some(p) = &self.panel else { return Ok(()) };
        let (win, w, h, pressed) = (p.win, p.w, p.h, p.pressed);
        let rects: Vec<(i32, i32, i32, i32)> = (0..2).map(|i| Self::panel_button(p, i)).collect();
        let mut img = Image::new(w, h, GREY);
        self.paint_own_frame(&mut img, "Shut down");
        let lines = ["Are you sure you want to close all windows", "and active programs and end this session?"];
        for (i, line) in lines.iter().enumerate() {
            let y = BY + TH + 18 + i as i32 * (self.regular.height() + 2) + self.regular.ascent;
            img.text(&self.regular, BX + 18, y, line, BLACK);
        }
        for (i, (x, y, bw, bh)) in rects.into_iter().enumerate() {
            let down = pressed == Some(i);
            button_face(&mut img, x, y, bw, bh, down);
            if i == 0 {
                // The default choice has a heavier outline.
                img.bevel(x - 1, y - 1, bw + 2, bh + 2, BLACK, BLACK);
            }
            let label = Self::PANEL_BUTTONS[i];
            let d = i32::from(down);
            img.text(&self.regular, x + (bw - self.regular.width(label)) / 2 + d, Self::baseline(&self.regular, y, bh) + d, label, BLACK);
        }
        self.put(win, &img, 0, 0)
    }

    fn panel_hit(&self, ex: i32, ey: i32) -> Option<usize> {
        let p = self.panel.as_ref()?;
        (0..2).find(|&i| {
            let (x, y, w, h) = Self::panel_button(p, i);
            ex >= x && ex < x + w && ey >= y && ey < y + h
        })
    }

    // ---- events ---------------------------------------------------------

    fn is_own(&self, win: Window) -> bool {
        self.menu.as_ref().is_some_and(|m| m.levels.iter().any(|l| l.win == win))
            || self.desk.iter().any(|t| t.win == win)
            || self.clients.iter().any(|c| c.frame == win)
            || self.wc.as_ref().is_some_and(|w| w.win == win)
            || self.panel.as_ref().is_some_and(|p| p.win == win)
            || self.list.as_ref().is_some_and(|l| l.win == win)
    }

    fn outline(&self, r: (i32, i32, i32, i32)) -> Res<()> {
        let rect = |k: i32| Rectangle {
            x: (r.0 + k) as i16,
            y: (r.1 + k) as i16,
            width: (r.2 - 1 - 2 * k).max(1) as u16,
            height: (r.3 - 1 - 2 * k).max(1) as u16,
        };
        self.conn.poly_rectangle(self.root, self.xor_gc, &[rect(0), rect(1), rect(2)])?;
        Ok(())
    }

    fn double_click(&mut self, win: Window, time: u32) -> bool {
        let (lw, lt) = self.last_click;
        if lw == win && time.wrapping_sub(lt) <= DOUBLE_CLICK_MS {
            self.last_click = (NONE, 0);
            true
        } else {
            self.last_click = (win, time);
            false
        }
    }

    /// Whether a root position is on the system menu's icon of a window.
    fn on_sysmenu(&self, win: Window, rx: i32, ry: i32) -> bool {
        self.idx(win).is_some_and(|i| {
            let c = &self.clients[i];
            c.deco() && rx >= c.x + BX && rx < c.x + BX + TH && ry >= c.y + BY && ry < c.y + BY + TH
        })
    }

    fn start_resize(&mut self, win: Window, dir: (i32, i32), rx: i32, ry: i32) -> Res<()> {
        let Some(i) = self.idx(win) else { return Ok(()) };
        let c = &self.clients[i];
        let orig = (c.x, c.y, c.fw(), c.fh());
        self.outline(orig)?;
        self.drag = Drag::Resize { win, dir, sx: rx, sy: ry, orig, cur: orig, drawn: true };
        Ok(())
    }

    /// Command key and the right button anywhere on a window: size it from
    /// the corner the pointer is nearest.
    fn resize_by_key(&mut self, win: Window, state: u16, rx: i32, ry: i32) -> Res<bool> {
        let Some(i) = self.idx(win) else { return Ok(false) };
        let c = &self.clients[i];
        if self.cmd_mask == 0 || state & self.cmd_mask == 0 || c.fullscreen || c.maximized || !c.resizable() {
            return Ok(false);
        }
        let dir = (if rx < c.x + c.fw() / 2 { -1 } else { 1 }, if ry < c.y + c.fh() / 2 { -1 } else { 1 });
        self.start_resize(win, dir, rx, ry)?;
        Ok(true)
    }

    fn button_press(&mut self, e: ButtonPressEvent) -> Res<()> {
        let (rx, ry, ex, ey) = (e.root_x as i32, e.root_y as i32, e.event_x as i32, e.event_y as i32);

        // A menu is up: the pointer is ours until it is put away.
        if let Some(m) = &self.menu {
            if e.detail == 4 || e.detail == 5 {
                return Ok(());
            }
            if self.menu_covers(rx, ry) {
                return self.menu_track(rx, ry);
            }
            let target = m.target;
            self.close_menu()?;
            // The second press of a double click on the system menu's icon
            // closes the window.
            if let Some(w) = target.filter(|&w| e.detail == 1 && self.on_sysmenu(w, rx, ry)) {
                let frame = self.idx(w).map(|i| self.clients[i].frame).unwrap_or(NONE);
                if self.double_click(frame, e.time) {
                    self.close(w)?;
                }
            }
            return Ok(());
        }

        // A list takes its own clicks; one anywhere else puts it away.
        self.list_closed = None;
        if let Some(l) = &self.list {
            if l.win == e.event {
                return self.list_press(e.detail, ey);
            }
            let kind = l.kind;
            self.close_list()?;
            self.list_closed = Some(kind);
        }

        // Click inside a client: focus, raise, and hand the click on.
        if let Some(i) = self.idx(e.event) {
            let win = self.clients[i].win;
            if self.focused != Some(win) || self.clients.last().map(|c| c.win) != Some(win) {
                self.focus(Some(win))?;
            }
            self.select_icon(None)?;
            let held = self.cmd_mask != 0 && u16::from(e.state) & self.cmd_mask != 0;
            let i = self.idx(win).unwrap();
            let c = &self.clients[i];
            let moved = e.detail == 1 && held && !c.fullscreen && !c.maximized;
            if moved {
                // Command key and the left button: move it from anywhere.
                self.drag = Drag::Move { win, dx: rx - c.x, dy: ry - c.y };
            }
            if moved || e.detail == 3 && self.resize_by_key(win, u16::from(e.state), rx, ry)? {
                // The click is ours: keep the pointer for the drag.
                let mask = EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION;
                self.conn.change_active_pointer_grab(NONE, e.time, mask)?;
                self.conn.allow_events(Allow::ASYNC_POINTER, e.time)?;
            } else {
                self.conn.allow_events(Allow::REPLAY_POINTER, e.time)?;
            }
            return Ok(());
        }
        if e.detail > 3 {
            return Ok(());
        }

        if self.panel.as_ref().is_some_and(|p| p.win == e.event) {
            if e.detail == 1 {
                let hit = self.panel_hit(ex, ey);
                self.panel.as_mut().unwrap().pressed = hit;
                self.drag = Drag::Panel;
                self.draw_panel()?;
            }
            return Ok(());
        }

        if self.wc.as_ref().is_some_and(|w| w.win == e.event) {
            if e.detail == 1 {
                let hit = self.wc_hit(ex, ey);
                self.wc.as_mut().unwrap().pressed = hit;
                self.drag = Drag::Wc;
                self.draw_warpcenter()?;
            }
            return Ok(());
        }

        if let Some(i) = self.desk.iter().position(|t| t.win == e.event) {
            self.select_icon(Some(i))?;
            let kind = self.desk[i].kind.clone();
            if e.detail == 3 {
                // The object's pop-up menu.
                let (items, target) = match kind {
                    DeskKind::Object(o) => (vec![item("Open", "", Action::Open(ObjRef::Desk(o)))], None),
                    DeskKind::Mini(w) => (self.system_menu(w), Some(w)),
                };
                return self.open_menu(items, rx, ry, target, e.time);
            }
            if e.detail != 1 {
                return Ok(());
            }
            if self.double_click(e.event, e.time) {
                return match kind {
                    DeskKind::Object(o) => self.open_object(ObjRef::Desk(o)),
                    DeskKind::Mini(w) => self.unminimize(w),
                };
            }
            let t = &self.desk[i];
            self.drag = Drag::Icon { i, dx: rx - t.x, dy: ry - t.y, sx: rx, sy: ry, moved: false };
            return Ok(());
        }

        if e.event == self.root {
            // The desktop itself.
            self.select_icon(None)?;
            if e.detail == 3 {
                let items = self.desktop_menu();
                return self.open_menu(items, rx, ry, None, e.time);
            }
            return Ok(());
        }

        let Some(i) = self.idx_frame(e.event) else { return Ok(()) };
        let win = self.clients[i].win;
        self.focus(Some(win))?;
        self.select_icon(None)?;
        let i = self.idx(win).unwrap();
        let c = &self.clients[i];
        let on_title = c.deco() && ey >= BY && ey < BY + TH && ex >= BX && ex < c.fw() - BX;
        if e.detail == 3 {
            if !self.resize_by_key(win, u16::from(e.state), rx, ry)? && on_title {
                let items = self.system_menu(win);
                self.open_menu(items, rx, ry, Some(win), e.time)?;
            }
            return Ok(());
        }
        if e.detail != 1 {
            return Ok(());
        }
        if on_title {
            if ex < BX + TH {
                // The system menu, under its icon.
                let (x, y, frame) = (c.x + BX, c.y + BY + TH, c.frame);
                self.last_click = (frame, e.time);
                let items = self.system_menu(win);
                return self.open_menu(items, x, y, Some(win), e.time);
            }
            let btn = c.buttons().iter().copied().find(|&b| c.button_x(b).is_some_and(|bx| ex >= bx && ex < bx + TH));
            match btn {
                Some(b) => {
                    self.clients[i].pressed = Some(b);
                    self.drag = Drag::Button { win, btn: b };
                    self.draw_frame(i)?;
                }
                None => {
                    let (maximized, resizable, dx, dy) = (c.maximized, c.resizable(), rx - c.x, ry - c.y);
                    if self.double_click(e.event, e.time) {
                        if resizable {
                            self.set_maximized(win, !maximized)?;
                        }
                    } else if !maximized {
                        self.drag = Drag::Move { win, dx, dy };
                    }
                }
            }
            return Ok(());
        }
        let dir = c.border_at(ex, ey);
        if dir != (0, 0) {
            self.start_resize(win, dir, rx, ry)?;
        }
        Ok(())
    }

    fn motion(&mut self, e: MotionNotifyEvent) -> Res<()> {
        let (rx, ry) = (e.root_x as i32, e.root_y as i32);
        if self.menu.is_some() {
            return self.menu_track(rx, ry);
        }
        match self.drag {
            Drag::Move { win, dx, dy } => {
                let Some(i) = self.idx(win) else { return Ok(()) };
                let (sw, sh, top) = (self.sw, self.sh, self.work_top());
                let c = &mut self.clients[i];
                c.x = (rx - dx).clamp(-(c.fw() - 40), sw - 40);
                c.y = (ry - dy).clamp(top - BY, (sh - BY - TH).max(top));
                self.conn.configure_window(c.frame, &ConfigureWindowAux::new().x(c.x).y(c.y))?;
            }
            Drag::Resize { win, dir, sx, sy, orig, cur, drawn } => {
                let Some(i) = self.idx(win) else { return Ok(()) };
                let c = &self.clients[i];
                let (extra_w, extra_h) = (c.fw() - c.w, c.fh() - c.h);
                let w = orig.2 - extra_w + dir.0 * (rx - sx);
                let h = orig.3 - extra_h + dir.1 * (ry - sy);
                let (w, h) = c.constrain(w.max(4 * TH), h.max(1));
                let x = if dir.0 < 0 { orig.0 + orig.2 - (w + extra_w) } else { orig.0 };
                let y = if dir.1 < 0 { orig.1 + orig.3 - (h + extra_h) } else { orig.1 };
                let new = (x, y, w + extra_w, h + extra_h);
                if new != cur {
                    if drawn {
                        self.outline(cur)?;
                    }
                    self.outline(new)?;
                    self.drag = Drag::Resize { win, dir, sx, sy, orig, cur: new, drawn: true };
                }
            }
            Drag::Button { win, btn } => {
                let Some(i) = self.idx(win) else { return Ok(()) };
                let c = &self.clients[i];
                let Some(bx) = c.button_x(btn) else { return Ok(()) };
                let (bx, by) = (c.x + bx, c.y + BY);
                let inside = rx >= bx && rx < bx + TH && ry >= by && ry < by + TH;
                let want = inside.then_some(btn);
                if c.pressed != want {
                    self.clients[i].pressed = want;
                    self.draw_frame(i)?;
                }
            }
            Drag::Icon { i, dx, dy, sx, sy, moved } => {
                if i >= self.desk.len() || (!moved && (rx - sx).abs() + (ry - sy).abs() < 5) {
                    return Ok(());
                }
                self.drag = Drag::Icon { i, dx, dy, sx, sy, moved: true };
                let (sw, sh) = (self.sw, self.sh);
                let t = &mut self.desk[i];
                t.placed = true;
                t.x = (rx - dx).clamp(0, (sw - CELL_W).max(0));
                t.y = (ry - dy).clamp(0, (sh - CELL_H).max(0));
                self.conn.configure_window(t.win, &ConfigureWindowAux::new().x(t.x).y(t.y))?;
                // It shows the desktop behind it, which has changed.
                self.draw_desk_icon(i)?;
            }
            Drag::Wc => {
                let on_bar = self.wc.as_ref().is_some_and(|w| w.win == e.event);
                let hit = if on_bar { self.wc_hit(e.event_x as i32, e.event_y as i32) } else { None };
                if self.wc.as_ref().is_some_and(|w| w.pressed != hit) {
                    self.wc.as_mut().unwrap().pressed = hit;
                    self.draw_warpcenter()?;
                }
            }
            Drag::Panel => {
                let Some(p) = &self.panel else { return Ok(()) };
                if e.event == p.win {
                    let hit = self.panel_hit(e.event_x as i32, e.event_y as i32);
                    if self.panel.as_ref().unwrap().pressed != hit {
                        self.panel.as_mut().unwrap().pressed = hit;
                        self.draw_panel()?;
                    }
                }
            }
            Drag::None => {
                // Over a sizing border the pointer shows which way it sizes.
                if let Some(i) = self.idx_frame(e.event) {
                    let c = &self.clients[i];
                    let dir = c.border_at(e.event_x as i32, e.event_y as i32);
                    if dir != c.zone {
                        let cursor = self.sizers.get(&dir).copied().unwrap_or(self.arrow);
                        self.conn.change_window_attributes(c.frame, &ChangeWindowAttributesAux::new().cursor(cursor))?;
                        self.clients[i].zone = dir;
                    }
                }
            }
        }
        Ok(())
    }

    fn button_release(&mut self, e: ButtonReleaseEvent) -> Res<()> {
        let (rx, ry) = (e.root_x as i32, e.root_y as i32);
        if self.menu.is_some() {
            if e.detail == 1 || e.detail == 3 {
                self.menu_release(rx, ry)?;
            }
            return Ok(());
        }
        // The right button ends only the resize it can begin.
        if e.detail != 1 && !(e.detail == 3 && matches!(self.drag, Drag::Resize { .. })) {
            return Ok(());
        }
        match std::mem::replace(&mut self.drag, Drag::None) {
            Drag::Move { win, .. } => self.send_configure(win)?,
            Drag::Resize { win, cur, drawn, .. } => {
                if drawn {
                    self.outline(cur)?;
                }
                if let Some(i) = self.idx(win) {
                    let c = &mut self.clients[i];
                    let (extra_w, extra_h) = (c.fw() - c.w, c.fh() - c.h);
                    (c.x, c.y, c.w, c.h) = (cur.0, cur.1, cur.2 - extra_w, cur.3 - extra_h);
                    self.apply_geometry(win)?;
                }
            }
            Drag::Button { win, btn } => {
                if let Some(i) = self.idx(win) {
                    let fire = self.clients[i].pressed == Some(btn);
                    let maximized = self.clients[i].maximized;
                    self.clients[i].pressed = None;
                    self.draw_frame(i)?;
                    if fire {
                        match btn {
                            // With the command key: a program that will not
                            // answer is cut off from the display instead.
                            Btn::Close if self.cmd_mask != 0 && u16::from(e.state) & self.cmd_mask != 0 => {
                                self.conn.kill_client(win)?;
                            }
                            Btn::Close => self.close(win)?,
                            Btn::Min => self.minimize(win)?,
                            Btn::Max => self.set_maximized(win, !maximized)?,
                        }
                    }
                }
            }
            Drag::Wc => {
                let Some(wc) = self.wc.as_mut() else { return Ok(()) };
                let pressed = wc.pressed.take();
                self.draw_warpcenter()?;
                if let Some(it) = pressed {
                    self.wc_fire(it)?;
                }
            }
            Drag::Panel => {
                if let Some(p) = self.panel.take() {
                    let Some(pressed) = p.pressed else {
                        self.panel = Some(p);
                        return Ok(());
                    };
                    self.conn.destroy_window(p.win)?;
                    if pressed == 0 {
                        self.running = false;
                    }
                }
            }
            Drag::Icon { .. } | Drag::None => {}
        }
        Ok(())
    }

    fn configure_request(&mut self, e: ConfigureRequestEvent) -> Res<()> {
        let Some(i) = self.idx(e.window) else {
            // Not ours (yet): pass the request through unchanged.
            self.conn.configure_window(e.window, &ConfigureWindowAux::from_configure_request(&e))?;
            return Ok(());
        };
        let (sw, sh, top) = (self.sw, self.sh, self.work_top());
        let c = &self.clients[i];
        let asked_w = if e.value_mask.contains(ConfigWindow::WIDTH) { e.width as i32 } else { c.w };
        let asked_h = if e.value_mask.contains(ConfigWindow::HEIGHT) { e.height as i32 } else { c.h };
        let covers = asked_w >= sw && asked_h >= sh;
        debug(|| {
            format!(
                "configure {:#x} {} mask={:?} x={} y={} w={} h={} fullscreen={} implied={} screen={sw}x{sh}",
                e.window, c.class, e.value_mask, e.x, e.y, e.width, e.height, c.fullscreen, c.implied
            )
        });
        if c.fullscreen {
            if covers || !c.implied {
                return self.send_configure(e.window);
            }
            // It took the screen by its size and now gives it back.
            self.set_fullscreen(e.window, false)?;
        } else if covers && !c.panel {
            // The size of the screen is a request for all of it.
            self.set_fullscreen(e.window, true)?;
            self.clients[i].implied = true;
            return Ok(());
        } else if c.maximized {
            // A maximized window stays the size it was given.
            return self.send_configure(e.window);
        }
        let c = &mut self.clients[i];
        if e.value_mask.contains(ConfigWindow::WIDTH) {
            c.w = (e.width as i32).max(1);
        }
        if e.value_mask.contains(ConfigWindow::HEIGHT) {
            c.h = (e.height as i32).max(1);
            c.fit_height(sh - top);
        }
        if e.value_mask.contains(ConfigWindow::X) {
            c.x = e.x as i32 - c.left();
        }
        if e.value_mask.contains(ConfigWindow::Y) {
            c.y = e.y as i32 - c.top();
            if c.decorated {
                c.y = c.y.max(top);
            }
        }
        self.apply_geometry(e.window)
    }

    fn property(&mut self, e: PropertyNotifyEvent) -> Res<()> {
        let Some(i) = self.idx(e.window) else { return Ok(()) };
        let a = self.atoms;
        if e.atom == a._NET_WM_NAME || e.atom == u32::from(AtomEnum::WM_NAME) {
            self.clients[i].title = self.read_title(e.window);
            self.draw_frame(i)?;
            if let Some(t) = self.desk.iter().position(|t| t.kind == DeskKind::Mini(e.window)) {
                self.draw_desk_icon(t)?;
            }
        } else if e.atom == u32::from(AtomEnum::WM_NORMAL_HINTS) {
            let was = self.clients[i].resizable();
            self.clients[i].hints = self.read_hints(e.window);
            if was != self.clients[i].resizable() {
                self.apply_geometry(e.window)?;
            }
        } else if e.atom == a._NET_WM_ICON {
            self.clients[i].net_icon = self.read_net_icon(e.window);
            let (inst, class, net) =
                (self.clients[i].instance.to_lowercase(), self.clients[i].class.to_lowercase(), self.clients[i].net_icon.clone());
            self.clients[i].icon = self.small_icon(&inst, &class, net);
            self.draw_frame(i)?;
            self.sync()?;
        } else if e.atom == a.WM_PROTOCOLS {
            let p = self.prop32(e.window, a.WM_PROTOCOLS);
            self.clients[i].wm_delete = p.contains(&a.WM_DELETE_WINDOW);
            self.clients[i].wm_take_focus = p.contains(&a.WM_TAKE_FOCUS);
        }
        Ok(())
    }

    fn client_message(&mut self, e: ClientMessageEvent) -> Res<()> {
        let a = self.atoms;
        let d = e.data.as_data32();
        if e.type_ == a._WARPWM_RESTART {
            self.restart = true;
            self.running = false;
            return Ok(());
        }
        let Some(i) = self.idx(e.window) else { return Ok(()) };
        if e.type_ == a._NET_WM_STATE {
            let names = |x: Atom| d[1] == x || d[2] == x;
            let want = |now: bool| match d[0] {
                0 => false,
                1 => true,
                _ => !now,
            };
            debug(|| format!("state {:#x} {} action={} {} {}", e.window, self.clients[i].class, d[0], d[1], d[2]));
            if names(a._NET_WM_STATE_FULLSCREEN) {
                let on = want(self.clients[i].fullscreen);
                self.set_fullscreen(e.window, on)?;
            }
            if names(a._NET_WM_STATE_MAXIMIZED_VERT) && names(a._NET_WM_STATE_MAXIMIZED_HORZ) {
                let on = want(self.clients[i].maximized);
                self.set_maximized(e.window, on)?;
            }
        } else if e.type_ == a.WM_CHANGE_STATE && d[0] == 3 {
            self.minimize(e.window)?;
        } else if e.type_ == a._NET_ACTIVE_WINDOW {
            if self.clients[i].visible() {
                self.focus(Some(e.window))?;
            } else {
                self.unminimize(e.window)?;
            }
        } else if e.type_ == a._NET_CLOSE_WINDOW {
            self.close(e.window)?;
        }
        Ok(())
    }

    fn expose(&mut self, win: Window) -> Res<()> {
        if self.menu.as_ref().is_some_and(|m| m.levels.iter().any(|l| l.win == win)) {
            self.draw_menu()
        } else if let Some(i) = self.desk.iter().position(|t| t.win == win) {
            self.draw_desk_icon(i)
        } else if let Some(i) = self.idx_frame(win) {
            self.draw_frame(i)
        } else if self.wc.as_ref().is_some_and(|w| w.win == win) {
            self.draw_warpcenter()
        } else if self.list.as_ref().is_some_and(|l| l.win == win) {
            self.draw_list()
        } else if self.panel.as_ref().is_some_and(|p| p.win == win) {
            self.draw_panel()
        } else {
            Ok(())
        }
    }

    fn screen_resized(&mut self, w: i32, h: i32) -> Res<()> {
        if (w, h) == (self.sw, self.sh) {
            return Ok(());
        }
        debug(|| format!("screen {}x{} -> {w}x{h}", self.sw, self.sh));
        (self.sw, self.sh) = (w, h);
        self.close_list()?;
        self.close_menu()?;
        self.set_wallpaper()?;
        if let Some(wc) = &self.wc {
            self.conn.configure_window(wc.win, &ConfigureWindowAux::new().width(w as u32))?;
        }
        if let Some(p) = &self.panel {
            self.conn.configure_window(p.win, &ConfigureWindowAux::new().x((w - p.w) / 2).y((h - p.h) / 3))?;
        }
        let top = self.work_top();
        let max = self.max_geometry();
        let wins: Vec<Window> = self.clients.iter().map(|c| c.win).collect();
        for win in wins {
            let i = self.idx(win).unwrap();
            let c = &mut self.clients[i];
            if c.fullscreen {
                (c.w, c.h) = (w, h);
                if c.maximized {
                    c.saved = max;
                }
            } else if c.maximized {
                (c.x, c.y, c.w, c.h) = max;
            } else if c.decorated {
                c.fit_height(h - top);
                c.x = c.x.clamp(-(c.fw() - 40), (w - 40).max(0));
                c.y = c.y.clamp(top - BY, (h - BY - TH).max(top));
            }
            self.apply_geometry(win)?;
        }
        self.sync()
    }

    fn key_press(&mut self, e: KeyPressEvent) -> Res<()> {
        if self.list.is_some() {
            return self.list_key(e);
        }
        if self.menu.is_some() {
            if self.keysym(&e) == 0xff1b {
                self.close_menu()?;
            }
            return Ok(());
        }
        // Caps Lock and Num Lock do not make it another key.
        let state = u16::from(e.state) & !(u16::from(ModMask::LOCK) | u16::from(ModMask::M2)) & 0xff;
        let hit = self.keys.iter().find(|(k, mods, _)| *k == e.detail && *mods == state).map(|(_, _, a)| a.clone());
        match hit {
            Some(action) => self.do_action(action, self.focused),
            None => Ok(()),
        }
    }

    fn handle(&mut self, ev: Event) -> Res<()> {
        match ev {
            Event::MapRequest(e) => match self.idx(e.window) {
                Some(_) => self.unminimize(e.window)?,
                None => self.manage(e.window)?,
            },
            Event::ConfigureRequest(e) => self.configure_request(e)?,
            Event::UnmapNotify(e) => {
                // Real unmaps of a managed client are reported on its frame;
                // synthetic ones (ICCCM withdraw) are sent to the root.
                let synthetic = e.response_type & 0x80 != 0;
                if let Some(i) = self.idx(e.window) {
                    if e.event == self.clients[i].frame || synthetic {
                        self.unmanage(e.window, false)?;
                    }
                }
            }
            Event::DestroyNotify(e) => self.unmanage(e.window, true)?,
            Event::PropertyNotify(e) => self.property(e)?,
            Event::ClientMessage(e) => self.client_message(e)?,
            Event::ButtonPress(e) => self.button_press(e)?,
            Event::ButtonRelease(e) => self.button_release(e)?,
            Event::MotionNotify(e) => self.motion(e)?,
            Event::Expose(e) if e.count == 0 => self.expose(e.window)?,
            Event::KeyPress(e) => self.key_press(e)?,
            Event::ConfigureNotify(e) if e.window == self.root => {
                self.screen_resized(e.width as i32, e.height as i32)?
            }
            Event::MappingNotify(_) => self.load_keymap()?,
            Event::Error(err) => {
                if std::env::var_os("WARPWM_DEBUG").is_some() {
                    eprintln!("warpwm: X error: {err:?}");
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// The clock, and launch feedback for programs that never opened a
    /// window.
    fn tick(&mut self) -> Res<()> {
        let now = clock_text();
        if self.wc.as_ref().is_some_and(|w| w.clock != now) {
            self.wc.as_mut().unwrap().clock = now;
            self.draw_warpcenter()?;
        }
        let before = self.launching.len();
        self.launching.retain(|(_, since)| since.elapsed() <= LAUNCH_TIMEOUT);
        if self.launching.len() != before {
            self.sync()?;
        }
        Ok(())
    }

    pub fn run(&mut self) -> Res<()> {
        use std::os::fd::AsRawFd;
        let fd = self.conn.stream().as_raw_fd();
        while self.running {
            self.conn.flush()?;
            let Some(mut ev) = self.conn.poll_for_event()? else {
                // Nothing to do: wait for the server, or for the clock.
                let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
                // SAFETY: one valid pollfd, for the length of the call.
                unsafe { libc::poll(&mut p, 1, 1000) };
                self.tick()?;
                continue;
            };
            // Collapse runs of pointer motion to the latest position.
            while let Event::MotionNotify(_) = ev {
                match self.conn.poll_for_event()? {
                    Some(next @ Event::MotionNotify(_)) => ev = next,
                    Some(other) => {
                        self.handle(ev)?;
                        ev = other;
                    }
                    None => break,
                }
            }
            self.handle(ev)?;
        }
        // Hand the clients back to the root so they survive a WM restart.
        self.close_menu()?;
        self.close_list()?;
        let wins: Vec<Window> = self.clients.iter().map(|c| c.win).collect();
        for w in wins {
            self.unmanage_quiet(w)?;
        }
        self.conn.set_input_focus(InputFocus::POINTER_ROOT, self.root, CURRENT_TIME)?;
        self.conn.flush()?;
        Ok(())
    }

    fn unmanage_quiet(&mut self, win: Window) -> Res<()> {
        if let Some(i) = self.idx(win) {
            let c = self.clients.remove(i);
            self.conn.reparent_window(win, self.root, (c.x + c.left()) as i16, (c.y + c.top()) as i16)?;
            // Minimized windows must be visible to the next window manager,
            // which only adopts mapped windows.
            self.conn.map_window(win)?;
            self.conn.destroy_window(c.frame)?;
        }
        Ok(())
    }
}

/// An XSETTINGS property holding string settings (little-endian).
fn xsettings(strings: &[(&str, &str)]) -> Vec<u8> {
    fn pad(b: &mut Vec<u8>) {
        while b.len() % 4 != 0 {
            b.push(0);
        }
    }
    let mut b = vec![0u8, 0, 0, 0];
    b.extend(1u32.to_le_bytes());
    b.extend((strings.len() as u32).to_le_bytes());
    for (name, value) in strings {
        b.extend([1u8, 0]);
        b.extend((name.len() as u16).to_le_bytes());
        b.extend(name.as_bytes());
        pad(&mut b);
        b.extend(1u32.to_le_bytes());
        b.extend((value.len() as u32).to_le_bytes());
        b.extend(value.as_bytes());
        pad(&mut b);
    }
    b
}

/// Ask the window manager on `$DISPLAY` to restart itself in place.
pub fn request_restart() -> Res<()> {
    let (conn, screen) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen].root;
    let atom = conn.intern_atom(false, b"_WARPWM_RESTART")?.reply()?.atom;
    let ev = ClientMessageEvent::new(32, root, atom, [0u32; 5]);
    conn.send_event(false, root, EventMask::SUBSTRUCTURE_NOTIFY, ev)?;
    // A round trip, so the server has acted on the request before we hang up.
    conn.get_input_focus()?.reply()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_art_is_offered_only_once_imported() {
        let dir = std::env::temp_dir().join(format!("warpwm-close-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("icons")).unwrap();
        assert_eq!(close_art(&dir), None);
        std::fs::write(dir.join("icons/button-close.png"), b"png").unwrap();
        assert_eq!(close_art(&dir), Some(dir.join("icons/button-close.png")));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
