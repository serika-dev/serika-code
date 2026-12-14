import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

// What the browser panel shows without a page: a new tab (search box and quick links), the
// browser turned off, or no browser installed, with how to get one on this system.
Flickable {
    id: start
    // "ready", "off", or "missing".
    property string mode: "ready"
    readonly property var dict: ipc.strings
    readonly property string os: Qt.platform.os
    readonly property bool mac: os === "osx" || os === "macos" || os === "darwin"
    readonly property bool windows: os === "windows"
    function tr(key, fallback, values) { return Format.tr(dict, key, fallback, values) }
    function focusSearch() { search.forceActiveFocus() }
    signal openRequested(string url)

    contentHeight: column.implicitHeight + 80
    boundsBehavior: Flickable.StopAtBounds
    clip: true
    SmoothWheel { flickable: start }

    function host(url) {
        const m = (url || "").match(/^[a-z]+:\/\/([^\/?#]+)/i)
        return m ? m[1].replace(/^www\./, "") : (url || "")
    }

    ColumnLayout {
        id: column
        width: Math.min(start.width - 48, 540)
        x: (start.width - width) / 2
        y: Math.max(28, (start.height - implicitHeight) / 2 - 24)
        spacing: 16

        // Badge
        Rectangle {
            Layout.alignment: Qt.AlignHCenter
            Layout.preferredWidth: 56
            Layout.preferredHeight: 56
            radius: 18
            gradient: Gradient {
                orientation: Gradient.Vertical
                GradientStop { position: 0; color: start.mode === "missing" ? Qt.lighter(Theme.warning, 1.05) : Theme.accent }
                GradientStop { position: 1; color: start.mode === "missing" ? Qt.darker(Theme.warning, 1.25) : Theme.accentHover }
            }
            Icon { anchors.centerIn: parent; name: start.mode === "missing" ? "alert-triangle" : (start.mode === "off" ? "power" : "globe"); size: 26; color: "white" }
        }
        Text {
            Layout.fillWidth: true
            horizontalAlignment: Text.AlignHCenter
            text: start.mode === "off" ? start.tr("BrowserOff", "The browser is turned off")
                  : start.mode === "missing" ? start.tr("BrowserMissing", "No browser found")
                  : start.tr("BrowserReady", "Serika's browser")
            color: Theme.text
            font.family: Theme.brand
            font.pixelSize: 21
            font.weight: Font.DemiBold
        }
        Text {
            Layout.fillWidth: true
            Layout.bottomMargin: 4
            horizontalAlignment: Text.AlignHCenter
            wrapMode: Text.WordWrap
            lineHeight: 1.2
            text: start.mode === "off" ? start.tr("BrowserOffHelp", "Turn it on in Settings → Browser to let Serika read docs, check a dev server, or follow links.")
                  : start.mode === "missing" ? start.tr("BrowserMissingWhich", "Serika drives a Chromium-based browser: Google Chrome, Microsoft Edge, Chromium, Brave or Vivaldi. Firefox and Safari can't be driven this way.")
                  : start.tr("BrowserReadyHelp", "A real browser with JavaScript. Ask Serika to look something up, or open a page yourself.")
            color: Theme.textDim
            font.family: Theme.sans
            font.pixelSize: 13
        }

        // ---- New tab: search and quick links
        Rectangle {
            visible: start.mode === "ready"
            Layout.fillWidth: true
            Layout.preferredHeight: 46
            radius: 23
            color: Theme.input
            border.width: 1
            border.color: search.activeFocus ? Theme.accent : Theme.border
            Behavior on border.color { ColorAnimation { duration: Theme.motionFast } }
            Icon { anchors.left: parent.left; anchors.leftMargin: 16; anchors.verticalCenter: parent.verticalCenter; name: "search"; size: 16; color: Theme.textDim }
            TextField {
                id: search
                anchors.fill: parent
                anchors.leftMargin: 42
                anchors.rightMargin: 16
                background: null
                color: Theme.text
                placeholderText: start.tr("BrowserAddress", "Search or enter a web address")
                placeholderTextColor: Theme.textDim
                selectionColor: Theme.accent
                selectedTextColor: "white"
                selectByMouse: true
                font.family: Theme.sans
                font.pixelSize: 14
                verticalAlignment: TextInput.AlignVCenter
                onAccepted: {
                    if (text.trim().length > 0) start.openRequested(text.trim())
                    text = ""
                }
            }
        }
        GridLayout {
            visible: start.mode === "ready"
            Layout.alignment: Qt.AlignHCenter
            Layout.topMargin: 6
            columns: Math.max(2, Math.min(4, Math.floor((column.width + 10) / 124)))
            columnSpacing: 10
            rowSpacing: 10
            Repeater {
                model: {
                    const home = ipc.settings.browserHome || "https://duckduckgo.com"
                    return [
                        { label: start.host(home), url: home, icon: "home" },
                        { label: "localhost:3000", url: "http://localhost:3000", icon: "terminal" },
                        { label: "localhost:5173", url: "http://localhost:5173", icon: "terminal" },
                        { label: "localhost:8080", url: "http://localhost:8080", icon: "terminal" },
                        { label: "GitHub", url: "https://github.com", icon: "git-branch" },
                        { label: "MDN", url: "https://developer.mozilla.org", icon: "book-open" },
                        { label: "docs.rs", url: "https://docs.rs", icon: "file-text" },
                        { label: "npm", url: "https://www.npmjs.com", icon: "package" }
                    ]
                }
                delegate: Rectangle {
                    required property var modelData
                    Layout.preferredWidth: 114
                    Layout.preferredHeight: 82
                    radius: 14
                    color: link.containsMouse ? Theme.hover : "transparent"
                    border.width: 1
                    border.color: link.containsMouse ? Theme.border : Theme.borderSubtle
                    scale: link.pressed ? 0.97 : 1
                    Behavior on color { ColorAnimation { duration: Theme.motionFast } }
                    Behavior on scale { NumberAnimation { duration: Theme.motionFast; easing.type: Theme.easeOut } }
                    ColumnLayout {
                        anchors.centerIn: parent
                        spacing: 8
                        Rectangle {
                            Layout.alignment: Qt.AlignHCenter
                            Layout.preferredWidth: 34
                            Layout.preferredHeight: 34
                            radius: 11
                            color: Theme.accentSoft
                            Icon { anchors.centerIn: parent; name: modelData.icon; size: 16; color: Theme.accentSecondary }
                        }
                        Text {
                            Layout.alignment: Qt.AlignHCenter
                            Layout.maximumWidth: 100
                            text: modelData.label
                            elide: Text.ElideRight
                            color: Theme.textSecondary
                            font.family: Theme.sans
                            font.pixelSize: 12
                        }
                    }
                    MouseArea {
                        id: link
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onClicked: start.openRequested(modelData.url)
                    }
                }
            }
        }

        // ---- Browser turned off
        ChipButton {
            visible: start.mode === "off"
            Layout.alignment: Qt.AlignHCenter
            primary: true
            iconName: "settings"
            text: start.tr("OpenBrowserSettings", "Browser settings")
            onClicked: ipc.panelRequested("settings:browser")
        }

        // ---- No browser: how to get one here
        Rectangle {
            visible: start.mode === "missing"
            Layout.fillWidth: true
            implicitHeight: installColumn.implicitHeight + 28
            radius: 14
            color: Theme.elevated
            border.width: 1
            border.color: Theme.borderSubtle
            ColumnLayout {
                id: installColumn
                anchors.left: parent.left
                anchors.right: parent.right
                anchors.top: parent.top
                anchors.margins: 14
                spacing: 10
                Text {
                    Layout.fillWidth: true
                    text: start.windows ? start.tr("BrowserGetWindows", "Microsoft Edge comes with Windows. If it was removed, install Edge or Google Chrome:")
                          : start.mac ? start.tr("BrowserGetMac", "Install one into Applications (or ~/Applications):")
                          : start.tr("BrowserGetLinux", "Install one with your package manager, then press Check again:")
                    wrapMode: Text.WordWrap
                    color: Theme.textSecondary
                    font.family: Theme.sans
                    font.pixelSize: 13
                }
                // Download pages (Windows, macOS)
                Flow {
                    visible: start.windows || start.mac
                    Layout.fillWidth: true
                    spacing: 8
                    Repeater {
                        model: start.windows
                               ? [{ label: "Microsoft Edge", url: "https://www.microsoft.com/edge/download" },
                                  { label: "Google Chrome", url: "https://www.google.com/chrome/" }]
                               : [{ label: "Google Chrome", url: "https://www.google.com/chrome/" },
                                  { label: "Microsoft Edge", url: "https://www.microsoft.com/edge/download" },
                                  { label: "Brave", url: "https://brave.com/download/" }]
                        delegate: ChipButton {
                            required property var modelData
                            iconName: "download"
                            text: modelData.label
                            onClicked: Qt.openUrlExternally(modelData.url)
                        }
                    }
                }
                // Package manager commands (Linux)
                Repeater {
                    model: (start.windows || start.mac) ? [] : [
                        { distro: "Ubuntu", command: "sudo snap install chromium" },
                        { distro: "Debian", command: "sudo apt install chromium" },
                        { distro: "Fedora", command: "sudo dnf install chromium" },
                        { distro: "Arch", command: "sudo pacman -S chromium" },
                        { distro: "Flatpak", command: "flatpak install flathub com.google.Chrome" }
                    ]
                    delegate: Rectangle {
                        required property var modelData
                        Layout.fillWidth: true
                        implicitHeight: 34
                        radius: 8
                        color: Theme.code
                        border.width: 1
                        border.color: Theme.borderSubtle
                        RowLayout {
                            anchors.fill: parent
                            anchors.leftMargin: 10
                            anchors.rightMargin: 4
                            spacing: 10
                            Text {
                                Layout.preferredWidth: 58
                                text: modelData.distro
                                color: Theme.textDim
                                font.family: Theme.sans
                                font.pixelSize: 12
                            }
                            Text {
                                Layout.fillWidth: true
                                text: modelData.command
                                elide: Text.ElideRight
                                color: Theme.text
                                font.family: Theme.mono
                                font.pixelSize: 12
                            }
                            IconButton {
                                implicitWidth: 26
                                implicitHeight: 26
                                icon: "copy"
                                iconSize: 13
                                tip: start.tr("Copy", "Copy")
                                onClicked: ipc.copyText(modelData.command)
                            }
                        }
                    }
                }
            }
        }
        RowLayout {
            visible: start.mode === "missing"
            Layout.alignment: Qt.AlignHCenter
            spacing: 8
            ChipButton {
                primary: true
                iconName: "folder"
                text: start.tr("BrowserChoose", "Choose a browser…")
                onClicked: ipc.panelRequested("settings:browser")
            }
            ChipButton {
                iconName: "refresh-cw"
                text: start.tr("CheckAgain", "Check again")
                onClicked: ipc.browserDetect()
            }
        }
    }
}
