# Building

Serika Code is a Cargo workspace. Release binaries are `serika` and `serika-desktop`.

## Dependencies

- Rust 1.88 or newer. 1.99 GNU was used for this tree on Windows.
- A C compiler and archiver, because SQLite is compiled into the binary (`rusqlite` `bundled`).
  - Windows with the MSVC Rust toolchain: Visual Studio Build Tools (the `cl` compiler).
  - Windows with the GNU Rust toolchain: LLVM MinGW (`MartinStorsjo.LLVM-MinGW.UCRT`). Dot-source `scripts/dev-env.ps1` before running `cargo`: it points `CC_x86_64_pc_windows_gnu` and `AR_x86_64_pc_windows_gnu` at LLVM MinGW's `clang` and `llvm-ar`, keeps Rust's bundled linker off LLVM MinGW's `PATH`, and wraps Rust's bundled GNU `dlltool` with LLVM MinGW's assembler so import libraries match GNU `ld`.
  - Linux (Debian / Ubuntu):
    ```bash
    sudo apt-get install build-essential pkg-config libssl-dev \
      libxkbcommon-x11-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev \
      libwayland-dev libgl1-mesa-dev libegl1-mesa-dev
    ./scripts/build-unix.sh
    ```
  - macOS (Apple Silicon & Intel):
    ```bash
    xcode-select --install
    ./scripts/build-unix.sh
    ```
  - The HTTP client uses the platform's native TLS stack (`native-tls`: SChannel on Windows, OpenSSL on Linux, Security.framework on macOS). Credentials use Windows Credential Manager, Linux Secret Service (`org.freedesktop.secrets`), and macOS Keychain Services. Without a Secret Service (headless Linux), sign-in falls back to `credentials.json` (mode 0600) in the config folder and logs a warning.
- Git, for the agent's git tools. The programs themselves build without it.
- A desktop session with OpenGL, for `serika-desktop`. The CLI does not need a GUI.

## Commands

```bash
cargo test --workspace
cargo build --release
```

The binaries are:

- `target/release/serika` (or `serika.exe`)
- `target/release/serika-desktop` (or `serika-desktop.exe`)

Copy them somewhere on `PATH` if you want to run `serika` from any directory.

## Desktop packages

The Qt desktop app (`qt/serika-code`) is packaged with its own Qt and the `serika` command line.
Releases build these in CI (`.github/workflows/desktop.yml`); you can run that workflow by hand
without a tag to get the files as artifacts.

- **Windows** (Qt 6.8 LLVM MinGW kit, plus [Inno Setup 6](https://jrsoftware.org/isinfo.php) for the installer):

  ```powershell
  .\scripts\package-qt.ps1 -Installer
  ```

  Writes `dist\serika-code\` (portable folder), a `.zip` of it and
  `dist\serika-code-<version>-windows-x64-setup.exe`. The installer script is
  `packaging\windows\serika-code.iss`.

- **Linux** (Qt 6.8, cmake, ninja, curl, dpkg-deb; build on the oldest distribution you
  support):

  ```bash
  packaging/linux/build.sh
  ```

  Writes `dist/serika-code-<version>-x86_64.AppImage` (with a `.zsync` for delta updates) and
  `dist/serika-code_<version>_amd64.deb`.

- **macOS** (a universal Qt 6.8 for macOS from the Qt installer, Xcode command line tools,
  cmake, and both Rust targets: `rustup target add aarch64-apple-darwin x86_64-apple-darwin`):

  ```bash
  bash packaging/macos/build.sh
  ```

  Writes `dist/serika-code-<version>-macos-universal.dmg`: `Serika Code.app` for Apple Silicon
  and Intel, with Qt inside (`macdeployqt`) and the `serika` command line in
  `Contents/MacOS/serika`, where the app looks for it. Its `Info.plist` comes from
  `qt/serika-code/app/Info.plist.in` (bundle id `dev.serika.SerikaCode`, version from
  `Cargo.toml`, macOS 12 or newer) and the icon is built from `qt/serika-code/app/*.png`.

  The app is signed ad hoc (`codesign --sign -`): there is no Developer ID or notarization, so
  macOS asks once before opening a downloaded copy (right-click › Open). For a quick local build
  without packaging: `cmake -S qt/serika-code -B build/qt -DCMAKE_PREFIX_PATH=<Qt>/macos && cmake --build build/qt`,
  then `open build/qt/serika-code.app` (it finds `target/debug/serika` from a checkout).

CI also builds the Qt app on Linux and macOS for every push (`qt-desktop` in
`.github/workflows/ci.yml`) and opens it once off screen, so a change that breaks either system
fails there.

## First run

```bash
serika doctor
serika auth login
serika
```

`serika doctor` checks the config file, the local database, model connectivity, and, when you are signed in, the usage endpoint. It does not print tokens.

## Tests that do not call Serika

`cargo test` uses local fixtures and a loopback HTTP server. It does not sign in to a real account and it does not spend usage. A live check is `serika models` or `serika doctor` after you authenticate.
