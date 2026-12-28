# The background picture on Linux: manual checks

Numbering goes on after 526. Results go to `../linux-test-results.md`. Notes: `../parts/background-image.md`.

527. **Off.** With a fresh config folder the window looks as before, in the light and the dark theme.
528. **Choosing.** Settings (Ctrl+,) ▸ Appearance ▸ Background picture: paste the full path of a photo and press Enter. Shortly after, it lies behind the tabs, toolbar, sidebar, list and status bar, centred and not distorted. Settings, popups, dialogs, Quick Look and the preview stay plain.
529. **Opacity.** Drag the slider: the picture follows when the button comes up. Tab to it: a focus ring, Left/Right by 1, Page Up/Down by 5, Home/End to 5 and 35. Orca reads its name and value. All text stays readable at 35 in both themes.
530. **Resizing.** Drag the window's edge, then maximize and restore: the picture stretches along and is sharp again a moment later; no flicker, no black areas. Once with fractional scaling (125 %): the picture is sharp.
531. **Drawing.** Scroll the list, the grid and the columns, hover rows, open and close the popups, two panes: nothing is left behind on the picture, scrolling is as smooth as without it.
532. **Theme and windows.** Change the theme with Settings open, and the system between light and dark: the picture's tint follows. A second window has the picture too, at its own size.
533. **A bad file.** Give the path of a text file named `.png`, then one that does not exist: the plain background and a notice in the status bar, no crash. Clear takes the picture away. Restart with a picture set: the window comes first, the picture right after.
534. **Browse….** Settings ▸ Appearance ▸ Browse…: The desktop's own dialog opens (GNOME and KDE, X11 and Wayland), shows png, jpg, webp, gif and bmp files, and starts in the picture's folder (in Pictures without one). Choose a file with spaces and ş or ı in its name: it shows at once. Cancel: nothing changes. The main window scrolls while the dialog is open.
535. **Browse… twice, and closing.** On Wayland, press Browse… again while the dialog is open: no second one. Close Settings, then Gezik, while it is open: the dialog goes, no crash.
536. **Clear and the keyboard.** Clear shows only with a path and takes the picture away. Tab goes field, Browse…, Clear; Space and Return press them; Orca reads "Background picture, Browse…" and "…, Clear".
537. **Without a portal.** With xdg-desktop-portal stopped and masked: zenity's dialog, without zenity kdialog's, with neither a message at the bottom of Settings; typing the path still works.
538. **Fit.** Settings ▸ Appearance ▸ Background fit, with a tall picture in a wide window: cover fills the window and cuts the picture off, contain shows all of it with the plain theme background beside it, stretch fills the window distorted; each shows at once. Drag the window's edge with contain: no black or differently colored areas beside the picture.
539. **Gezik's own copy.** Choose a picture with Browse…: the field shows its bare name and the file is in `backgrounds/` in the config folder. Move the original away and restart: the picture is still there. Choose another of the same name: it shows, and only the new copy is in the folder. Clear: the folder is empty, the originals untouched. Type a full path and press Enter, then Tab: one copy.
540. **A bad choice.** With a picture set, type the path of a text file named `.png`: a message at the bottom of Settings, the old picture stays.
