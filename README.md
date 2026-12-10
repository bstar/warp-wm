# warpwm

An X11 window manager with the OS/2 Warp 4 look and feel, written in Rust.
It is meant to run nested: one window (or one workspace) of your normal
Wayland compositor holds a complete Workplace Shell style desktop, with
ordinary Linux programs running inside it.

The icons, title-bar buttons, screen fonts and desktop bitmaps are not
redrawn. `warpwm import` copies them out of an OS/2 Warp 4 CD image that you
supply and converts them to PNG and BDF files in your data directory. None of
that material is part of this repository.

It is a sibling of [nextwm](https://github.com/bstar/nextstep-wm), which does
the same for NeXTSTEP 3.0.

## Build

    nix shell nixpkgs#cargo nixpkgs#rustc -c cargo build --release

The binary is `target/release/warpwm`. It needs only an X server at run time.

## Import the originals

    warpwm import /path/to/warp4.iso
    warpwm icons          # list the names you can use in the config

`SOURCE` is the CD image itself (the ISO 9660 file system is read directly, no
mount needed) or a directory holding the CD's files. The importer unpacks
what it needs from the installation archives (`OS2IMAGE/DISK_n/*`, IBM's
PACK2 format with its FTCOMP compression), reads the resources out of the LX
libraries, and writes to `$XDG_DATA_HOME/warpwm`:

* `icons/`: the Workplace Shell's object icons (`PMWP.DLL`), at 40 pixels
  with a 20 pixel `-mini` version each; the title-bar buttons
  (`PMMRGRES.DLL`); the WarpCenter's bitmaps (`SCENTER.DLL`);
* `fonts/`: WarpSans and WarpSans Bold, the 9 point screen fonts from the
  display driver's resources (`DSPRES.DLL`), as BDF. Window titles, menus and
  icon titles are drawn with them, pixel for pixel;
* `backgrounds/`: the desktop bitmaps from `\OS2\BITMAP`.

Without an import warpwm still runs, with plain stand-in icons, hand-drawn
buttons and Helvetica.

### Antialiased text

The original screen fonts are bitmaps, sharp at the resolutions of the time
and small on a modern display. `smooth_fonts = true` draws the text
antialiased instead, from
[Workplace Sans](https://www.altsan.org/creative/fonts/workplace/), Alex
Taylor's outline rendition of WarpSans (SIL Open Font License). Put the two
files from its TrueType archive in the data directory:

    $XDG_DATA_HOME/warpwm/fonts/WorkplaceSans.ttf        (wpsu.ttf)
    $XDG_DATA_HOME/warpwm/fonts/WorkplaceSans-Bold.ttf   (wpsub.ttf)

`font_size` is the em in pixels; 15 matches WarpSans at 9 points.

## Run

    warpwm nested                 # 1024x768
    warpwm nested 1600x1000
    warpwm nested --fullscreen    # the monitor in use, at its resolution (niri)
    warpwm nested 1280x1024 --fullscreen   # that size, stretched over it

`nested` starts a rootful Xwayland window in the current Wayland session and
manages it; the X server exits with the window manager. The desktop follows
the size of that window, so tiling or fullscreening it in the host compositor
just works. Plain `warpwm` manages whatever `$DISPLAY` points at (Xephyr, a
real X server).

Programs launched from the desktop get `DISPLAY` set and are steered to X11
(`GDK_BACKEND`, `QT_QPA_PLATFORM`, ...) so they open inside the Warp desktop
and not on the host compositor.

### As a session of its own

On an X server of its own, warpwm is the whole desktop.
`share/xsessions/warpwm.desktop` is the session file a login screen lists;
`warpwm` has to be on the session's `PATH`:

    sudo install -Dm644 share/xsessions/warpwm.desktop /usr/local/share/xsessions/warpwm.desktop

From a console, `startx /path/to/warpwm` does the same. **Shut down** ends
the session.

## Using it

* **Windows**: a title bar with the system menu at the left (the window's
  icon: click for the menu, double-click to close) and Close, Minimize and
  Maximize buttons at the right; a sizing border all round. The active
  window's title is dark blue, the others grey. Double-click the title to
  maximize or restore. Click to focus.
* **Desktop**: objects down the left edge. Double-click opens one, or brings
  its open window forward; an object whose program is open is cross-hatched
  ("in use"). Drag to move one. The right button gives an object's or the
  desktop's pop-up menu.
* **WarpCenter** (top edge): the OS/2 Warp button lists the installed
  programs (`.desktop` entries): type to search, Up/Down and Return or a
  click to start one, Escape or a click elsewhere to put the list away. Then
  the Window List, Shut down, the tray of small objects, and the clock.
* **Window List**: Ctrl+Esc, or its button or object. Return or a click
  brings a window forward, minimized or not.
* **Keys**, as in Presentation Manager: Alt+F4 close, Alt+F5 restore, Alt+F9
  minimize, Alt+F10 maximize, Alt+Esc and Alt+Tab next window, Ctrl+Esc
  Window List.
  `pm_keys = false` gives them back to the programs.
* **Command key** (Alt by default): with Space, the programs list; with Home,
  full screen for the focused window, over the WarpCenter, and back. It works
  on any window, so a game need not be told to do it itself. Hold it and drag
  anywhere on a window with the left button to move it, or with the right
  button to size it.
* The text clipboard is shared with the Wayland session around the nested
  display. This needs `wl-paste` and `wl-copy` (wl-clipboard).
* Programs started in the session get a session bus on which the outer
  desktop's portal does not exist, so Chromium and others show their own Open
  and Save dialogs inside the session. `hide_portal = false` turns this off.
* `warpwm restart` reloads the window manager and its configuration in place;
  open windows stay open.

## Configuration

`$XDG_CONFIG_HOME/warpwm/config` is written on first run, with every setting
described in it:

    background = #1C3F6E
    wallpaper = dtopbgnd           # an imported background, a PNG, or none
    command_key = alt            # alt | super | none
    pm_keys = true
    smooth_fonts = false         # antialiased text, see above
    warpcenter = true

    # object ICON | TITLE | WM_CLASS[,WM_CLASS...] | COMMAND
    object OS2Window   | OS/2 Window | kitty    | kitty
    object Connections | WebExplorer | Chromium | chromium --ozone-platform=x11
    object Folder      | Programs    |          | @programs
    # the same, small, in the WarpCenter
    tray OS2Window | OS/2 Window | kitty | kitty

    # original icon for a program that has no object
    icon Gimp = Bitmap

`ICON` is an imported icon name or a path to a PNG. The `WM_CLASS` list is how
an object recognises its program's windows (`xprop WM_CLASS`). A program with
no mapping shows the icon it supplies itself (`_NET_WM_ICON`), or the original
default program icon.

## Layout

    src/wm.rs       window manager, desktop objects, WarpCenter, lists, menus
    src/canvas.rs   software drawing; everything is rendered client-side
    src/bdf.rs      bitmap fonts: the imported WarpSans, or the built-in Adobe
                    Helvetica 75dpi BDFs (fonts/COPYING); outline fonts, antialiased
    src/glyphs.rs   glyphs the bitmap fonts lack, from system fonts; emoji
    src/import.rs   the importer; under src/import/ the readers for ISO 9660,
                    PACK2/FTCOMP archives, LX resources, OS/2 icons and
                    bitmaps, and OS/2 bitmap fonts

## Not done

* Folders are not windows of icons: the Programs object opens a list.
* The Shredder is decorative; objects are placed by the configuration, and a
  dragged one goes back to its place at the next start.
* The frame, menus and WarpCenter bar are drawn from measurements of the
  original; only the bitmaps inside them are the originals.
* One screen.
