# oiio app icon

The canonical desktop mark is `icon-1024.png`: the gold oiio atom logo on a
transparent background. `icon-256.png` is the compact transparent PNG embedded
by `assets/icons/jcode.svg` for the UI and bundled into the app.

`packaging/windows/jcode.ico` carries transparent 16, 24, 32, 48, 64, 128 and
256 px frames for the executable resource, tray icon, installer, Start Menu
and desktop shortcuts. Packaging copies `icon-1024.png` to `OiiO.png` in the
Windows zip.

To regenerate the sizes from the 1024 px master (Pillow):

```py
from PIL import Image
master = Image.open("assets/app-icon/icon-1024.png").convert("RGBA")
master.save("assets/app-icon/icon-256.png", optimize=True)
master.save(
    "packaging/windows/jcode.ico",
    format="ICO",
    sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)],
)
```
