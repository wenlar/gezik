# background-image: a picture behind the main window — notes

Request: issue #192. Branch: `feat/background-image`. Off by default.

## What it does

- `[layout] background-picture` (a full path or a token's, empty = none) and `background-opacity` (5-35, default 20), both on Settings ▸ Appearance.
- The picture covers the whole main window (centred, its aspect kept, the rest cut off) and shows behind the tabs, the toolbar, the sidebar, the list, the grid, the columns, the filter bar and the status bar, in both panes. The preview, the operations panel, the drop stack, the command output, popups, dialogs, Quick Look and Settings keep their own opaque background.
- Left out: blur, a picture per folder, a transparent window, a choice of fit and alignment.

## How

- `backdrop.rs`: per window one opaque RGB copy of exactly the window's size in pixels, **already mixed** with the theme's background. So the renderer copies pixels and, since an opaque picture covers the line, draws nothing under it, the window's background included. No alpha, no scaling while drawing.
- A thread decodes (one at a time), 150 ms after the last change of size, settings or theme background. The original is dropped there. While a window is being resized the old copy is stretched over it. A copy that is no longer wanted is not made, or thrown away.
- `Theme.backdrop` (set only in the main window; `Theme` is per window) makes the layers that fill the window transparent: `chrome-fill`, `sheet-fill`. With the feature off they are the same colors as before and there is no picture element.
- A file that cannot be read: plain background, a notice in the status bar and on stderr. The next change of the settings, the theme or the size tries again.

## Browse… and Clear

Only this path has them (`SettingItem.browse`); other paths are typed. The chosen path is written exactly as a typed one (`settings_window::commit`). Clear shows while a path is set and writes an empty one.

`gezik_platform::choose_picture` opens the system's dialog, limited to what `can_decode` takes, in the folder of the picture set now, else in Pictures. It returns at once; the answer comes back through the event loop with the dialog's number, so a late answer after Settings closed (or was opened again) is dropped. Settings holds the open dialog: a second press does nothing, and closing Settings or Gezik closes the dialog.

- Windows: `IFileOpenDialog` on a thread of its own, owned by the Settings window (Windows disables it meanwhile). To close it from outside, a timer in the dialog's own message loop looks at a flag every 100 ms.
- macOS: `NSOpenPanel` as a sheet of the Settings window.
- Linux: `org.freedesktop.portal.FileChooser` over Gezik's own D-Bus client; if that does not work, zenity, else kdialog; else a message in the status line. Modal on X11 through the portal only: Wayland needs the xdg-foreign protocol (a crate more), and zenity and kdialog are started without a parent.

No new dependency. The release exe (Windows): +49 KB (33 482 752 to 33 532 928 bytes).

## What the opacity means

The percent of the picture in the mix with the theme's background color; the rest is the background. The upper end is 35 because there the built-in themes' main text still has 4.5:1 on the picture's worst pixel (white under a dark theme, black under a light one). Muted text would fall to about 2:1, so it is moved towards the main text's color as far as needed (`theme_rules::muted_on_picture`). A test covers every built-in theme, every opacity and both pixels. Not adjusted: colored text (Git marks, red warnings, the accent) and themes of the user's own whose main text has little contrast to begin with.

## Measurements

Windows 11, i9-14900K, 2026-12-28. Headless: the software renderer line by line, as on Windows, without the window and GDI. A folder of 5000 files in the list, the dark theme, a 1920x1080 picture. Profile `measure`; the middle of three runs, taken in turn; "master" is origin/master's code with the same measuring test.

| | master | off | on | on / off |
|---|---|---|---|---|
| Scroll frame, 900x600 | 6.7 ms | 6.6 ms | 7.1 ms | 1.08 |
| Scroll frame, 2560x1440 | 19.1 ms | 18.8 ms | 24.1 ms | 1.29 |
| Whole window, 900x600 | 2.1 ms | 2.1 ms | 3.0 ms | 1.46 |
| Whole window, 2560x1440 | 5.3 ms | 5.4 ms | 11.3 ms | 2.10 |
| Private memory, 900x600 | 5.5 MB | 5.6 MB | 7.1 MB | +1.5 MB |
| Private memory, 2560x1440 | 7.5 MB | 7.8 MB | 18.2 MB | +10.3 MB |

The memory is the copy: width x height x 3 bytes (1.5 MB and 10.5 MB). While a picture is being decoded the original is there as well (1920x1080: 8 MB; at most 256 MB). Memory is of the test process, not of Gezik's own.

To repeat, with `BACKDROP_SETTINGS` empty (off) or `[layout]`, a line break and `background-picture = 'PICTURE'`:

```
cargo test --profile measure -p gezik --bin gezik backdrop::tests::measure -- --ignored --nocapture
```

`backdrop::tests::pictures` writes pictures of the window into the folder `BACKDROP_OUT`. It also checks that partial frames add up to the same picture as a whole one.

## Known limits

- The copy stays while the window is minimized or in the tray.
- A picture replaced under the same name shows only after the next change of the settings, the theme background or the size.
- By hand on Windows, before a release: Browse… opens the dialog over Settings, which does not react meanwhile, while the main window still scrolls; it starts in the picture's folder, or in Pictures; choosing a file shows the picture; Esc changes nothing; closing Gezik from the tray while the dialog is open ends both; Narrator reads "Background picture, Browse…" and "Background picture, Clear".
- Not tried in a real window (Windows, macOS, Linux): see `../checklists/background-image-*.md`.
