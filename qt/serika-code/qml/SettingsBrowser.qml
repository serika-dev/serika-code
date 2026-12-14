import QtQuick
import QtQuick.Dialogs
import QtQuick.Layouts

ColumnLayout {
    id: section
    spacing: 24
    readonly property var dict: ipc.strings
    function t(key, fallback) { return Format.tr(dict, key, fallback) }
    readonly property var installs: ipc.browserInstalls
    readonly property var found: installs.browsers || []
    readonly property string configured: ipc.settings.browserPath || ""
    readonly property string detected: installs.detected || ipc.settings.browserDetected || ""
    readonly property string detectedName: installs.detectedName || ""
    readonly property string profile: installs.profile || ipc.settings.browserProfile || ""
    readonly property string os: Qt.platform.os
    readonly property bool mac: os === "osx" || os === "macos" || os === "darwin"
    // The configured path is one of the found browsers, or a program picked by hand.
    readonly property bool custom: configured.length > 0 && !found.some(function (b) { return b.path === configured })
    property bool showCustom: false

    Component.onCompleted: ipc.browserDetect()
    Connections {
        target: ipc
        function onSettingsChanged() { ipc.browserDetect() }
    }

    FileDialog {
        id: picker
        title: section.t("BrowserPick", "Choose a Chromium-based browser")
        currentFolder: section.mac ? "file:///Applications" : ""
        nameFilters: Qt.platform.os === "windows" ? [section.t("Programs", "Programs") + " (*.exe)", section.t("AllFiles", "All files") + " (*)"] : []
        onAccepted: ipc.setSetting("browser_path", ipc.localPath(selectedFile))
    }

    SettingsCard {
        title: section.t("BrowserSection", "Agent browser")
        description: section.t("BrowserSectionHelp", "Serika can open pages, read them, click, type, and scroll in a real browser, the same way you would. You can watch and take over in the Browser panel.")
        SettingRow {
            heading: section.t("BrowserEnable", "Let Serika use the browser")
            help: section.t("BrowserEnableHelp", "Applies to chats that use Serika models. Navigation is allowed in every permission mode; clicking and typing follow the permission mode.")
            Toggle {
                checked: ipc.settings.browserEnabled !== false
                onToggled: (v) => ipc.setSetting("browser_enabled", v)
            }
        }
        SettingRow {
            heading: section.t("BrowserHome", "Start page")
            help: section.t("BrowserHomeHelp", "Opened from the empty Browser panel.")
            stacked: true
            PathField {
                width: parent.width
                value: ipc.settings.browserHome || ""
                placeholder: "https://duckduckgo.com"
                onCommitted: (text) => ipc.setSetting("browser_home", text)
            }
        }
        SettingRow {
            heading: section.t("BrowserBinary", "Browser program")
            help: section.detected.length > 0
                  ? (section.configured.length > 0 ? section.t("BrowserUsing", "Using") : section.t("BrowserDetected", "Found:"))
                    + " " + (section.detectedName || section.detected) + ". "
                    + section.t("BrowserBinaryHelp2", "Any Chromium-based browser works: Chrome, Edge, Chromium, Brave or Vivaldi. A change applies the next time the browser opens.")
                  : section.t("BrowserNoneHelp", "No Chromium-based browser was found. Install Google Chrome, Microsoft Edge, Chromium, Brave or Vivaldi, or choose its program here.")
            stacked: true
            ColumnLayout {
                width: parent.width
                spacing: 8
                RowLayout {
                    Layout.fillWidth: true
                    spacing: 8
                    Select {
                        Layout.fillWidth: true
                        value: section.custom || section.showCustom ? "custom" : section.configured
                        options: {
                            const list = [{ value: "", label: section.t("BrowserAutomatic", "Automatic") +
                                            (section.detectedName.length > 0 && section.configured.length === 0 ? " (" + section.detectedName + ")" : "") }]
                            for (let i = 0; i < section.found.length; i++)
                                list.push({ value: section.found[i].path, label: section.found[i].name })
                            list.push({ value: "custom", label: section.t("BrowserOther", "Another program…") })
                            return list
                        }
                        onPicked: (value) => {
                            if (value === "custom") { section.showCustom = true; picker.open(); return }
                            section.showCustom = false
                            ipc.setSetting("browser_path", value)
                        }
                    }
                    ChipButton {
                        text: section.t("Browse", "Browse…")
                        iconName: "folder"
                        onClicked: picker.open()
                    }
                }
                PathField {
                    visible: section.custom || section.showCustom
                    Layout.fillWidth: true
                    mono: true
                    value: section.configured
                    placeholder: Qt.platform.os === "windows" ? "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe"
                               : section.mac ? "/Applications/Google Chrome.app" : "/usr/bin/chromium"
                    onCommitted: (text) => ipc.setSetting("browser_path", text)
                }
                Text {
                    visible: section.detected.length > 0
                    Layout.fillWidth: true
                    text: section.detected
                    elide: Text.ElideMiddle
                    color: Theme.textDim
                    font.family: Theme.mono
                    font.pixelSize: 11
                }
            }
        }
    }

    SettingsCard {
        title: section.t("BrowserPrivacy", "Privacy")
        SettingRow {
            heading: section.t("BrowserProfile", "Separate profile")
            help: section.t("BrowserProfileHelp", "The agent browser has its own cookies and history, apart from your everyday browser. Sites you sign in to stay signed in between sessions.")
            ChipButton {
                text: section.t("StopBrowser", "Close browser")
                iconName: "x"
                onClicked: ipc.browserClose()
            }
        }
        SettingRow {
            heading: section.t("BrowserOpenData", "Browser data")
            help: section.profile
            ChipButton {
                enabled: section.profile.length > 0
                text: section.t("OpenFolder", "Open folder")
                iconName: "folder"
                onClicked: Qt.openUrlExternally(ipc.folderUrl(section.profile))
            }
        }
    }
}
