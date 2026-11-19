The app icon: a white A on a dark ground with a spark inside it, standing on a base line.

`icon.svg` is the source (1024 px, the macOS icon grid: an 824 px rounded square). The PNG, ICNS and
ICO files are generated from it — render the SVG to a 1024 px PNG and run

    yarn --cwd app tauri icon <that.png> -o <a scratch folder>

then copy over the files that are already here (the command also writes `android/` and `ios/`
folders, which this app does not use).

`tray-template.png` and `tray-busy/` are the menu-bar images. They are not derived from the icon.
