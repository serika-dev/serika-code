## Install

| System | Desktop app | Command line only |
| --- | --- | --- |
| Windows 10/11 (x64) | `serika-code-<version>-windows-x64-setup.exe` | `serika-code-x86_64-pc-windows-msvc.zip`, or `irm https://github.com/serika-dev/serika-code/releases/latest/download/install.ps1 \| iex` |
| macOS 12+ (Apple Silicon and Intel) | `serika-code-<version>-macos-universal.dmg` | `curl -fsSL https://github.com/serika-dev/serika-code/releases/latest/download/install.sh \| bash` |
| Linux (x86_64) | `serika-code-<version>-x86_64.AppImage` or `serika-code_<version>_amd64.deb` | `curl -fsSL https://github.com/serika-dev/serika-code/releases/latest/download/install.sh \| bash` |

**macOS:** open the .dmg and drag Serika Code onto Applications. The app is not notarized by
Apple, so the first time you open it macOS says it cannot check it for malicious software. In
Applications, right-click (or Control-click) Serika Code and choose **Open**, then **Open** again.
On macOS 15 and later, if there is no Open button: try to open it once, then go to System
Settings › Privacy & Security and click **Open Anyway**. You only do this once. `install.sh`
installs the app without this prompt.

**Linux:** make the AppImage executable (`chmod +x serika-code-*.AppImage`) and run it, or install
the .deb with `sudo apt install ./serika-code_<version>_amd64.deb`.

Every file has a `.sha256` next to it, and `SHA256SUMS` lists them all.
