import QtQuick
import QtQuick.Controls
import QtQuick.Layouts
import QtQuick.Window

// The browser Serika and you share: tabs, an address bar, and the live page filling the pane.
// The page renders at the pane's own size (divided by the zoom) and at the screen's pixel
// density, so it is never letterboxed and stays sharp on high-DPI screens.
FocusScope {
    id: panel
    readonly property var dict: ipc.strings
    readonly property var frame: ipc.browser
    readonly property var tabs: frame.tabs || []
    // Running as soon as the browser reports tabs; a blank new tab has no picture yet.
    readonly property bool running: frame.running === true && tabs.length > 0
    readonly property string url: frame.url || ""
    readonly property bool blank: !running || url === "about:blank" || url === ""
    // The live picture runs whenever the panel is on screen, also while another app has focus
    // (watching Serika browse from elsewhere is the point); only a minimized window pauses it.
    readonly property bool onScreen: visible && Window.visibility !== Window.Minimized && Window.visibility !== Window.Hidden
                                     && Qt.application.state !== Qt.ApplicationSuspended && Qt.application.state !== Qt.ApplicationHidden
    readonly property bool wantStream: onScreen && running && !blank
    readonly property bool loading: ipc.browserLoading && running && !blank
    readonly property bool enabledInSettings: ipc.settings.browserEnabled !== false
    // A fresh check (browserInstalls) wins over the one settings made at start.
    readonly property bool detected: ipc.browserInstalls.detected !== undefined
                                     ? (ipc.browserInstalls.detected || "").length > 0
                                     : (ipc.settings.browserDetected || "").length > 0
    readonly property real zoom: Number(ipc.ui.browserZoom) > 0 ? Number(ipc.ui.browserZoom) : 1
    // Device pixels per logical pixel of the screen this panel is on.
    readonly property real dpr: Screen.devicePixelRatio > 0 ? Screen.devicePixelRatio : 1
    readonly property bool mac: Qt.platform.os === "osx" || Qt.platform.os === "macos" || Qt.platform.os === "darwin"
    // Serika is driving: a tool call just ran (or, in the demo, the sample says so).
    property bool agentActive: Number(frame.agentAt || 0) > Date.now()
    property string dismissedError: ""
    property string lastAddress: ""

    function tr(key, fallback, values) { return Format.tr(dict, key, fallback, values) }
    function go(text) {
        const value = (text || "").trim()
        if (value.length === 0) return
        lastAddress = value
        ipc.browserOpen(value)
        viewport.forceActiveFocus()
    }
    function setZoom(value) {
        const z = Math.max(0.5, Math.min(2, Math.round(value * 10) / 10))
        ipc.setUi("browserZoom", z)
    }
    function host(u) {
        const m = (u || "").match(/^[a-z]+:\/\/([^\/?#]+)/i)
        return m ? m[1].replace(/^www\./, "") : (u || "")
    }
    function isLocal(u) { return /^https?:\/\/(localhost|127\.|0\.0\.0\.0|\[::1\]|[^\/]*\.localhost)/i.test(u || "") }
    function activeTabId() {
        const active = tabs.filter(function (t) { return t.active === true })[0]
        return active ? active.id : ""
    }
    function closeTab(id) { if (running && id) ipc.browserCloseTab(id) }
    function switchTo(id) {
        if (!running || id === activeTabId()) return
        ghost.hold()
        ipc.browserSwitchTab(id)
    }
    function newTab() {
        if (running) ipc.browserNewTab("")
        Qt.callLater(function () { startPage.focusSearch() })
    }
    function reloadOrStop() {
        if (!running || blank) return
        if (loading) ipc.browserStop()
        else ipc.browserReload()
    }
    function focusAddress() {
        address.forceActiveFocus()
        address.selectAll()
    }
    // DevTools modifier bits: Alt 1, Ctrl 2, Meta/Command 4, Shift 8. Qt reports Command as
    // Control on macOS, and the Control key as Meta.
    function modifiers(m) {
        let out = 0
        if (m & Qt.AltModifier) out |= 1
        if (m & Qt.ControlModifier) out |= mac ? 4 : 2
        if (m & Qt.MetaModifier) out |= mac ? 2 : 4
        if (m & Qt.ShiftModifier) out |= 8
        return out
    }

    // Each panel holds the live picture while it shows a page; moving between docks makes a new panel.
    property bool streamHeld: false
    function holdStream(on) {
        if (on === streamHeld) return
        streamHeld = on
        ipc.browserStream(on)
    }
    onWantStreamChanged: holdStream(wantStream)
    Component.onCompleted: {
        holdStream(wantStream)
        syncTabs()
        ipc.browserDetect()
    }
    Component.onDestruction: holdStream(false)

    // Tabs live in a model that is updated in place, so updates never rebuild (and flicker) the strip.
    ListModel { id: tabModel }
    onFrameChanged: syncTabs()
    function syncTabs() {
        // From ipc directly: the panel's own bindings may not have caught up inside this handler.
        const f = ipc.browser
        const live = f.running === true && (f.tabs || []).length > 0
        const list = live ? f.tabs : [{ id: "", title: "", url: "", favicon: "", active: true, loading: false }]
        for (let i = 0; i < list.length; i++) {
            const t = list[i]
            const row = { tabId: t.id || "", title: t.title || "", url: t.url || "", favicon: t.favicon || "",
                          active: t.active === true, tabLoading: t.loading === true }
            if (i < tabModel.count && tabModel.get(i).tabId !== row.tabId) {
                let found = -1
                for (let j = i + 1; j < tabModel.count; j++)
                    if (tabModel.get(j).tabId === row.tabId) { found = j; break }
                if (found >= 0) tabModel.move(found, i, 1)
                else tabModel.insert(i, row)
            }
            if (i < tabModel.count) {
                const old = tabModel.get(i)
                if (old.title !== row.title || old.url !== row.url || old.favicon !== row.favicon
                        || old.active !== row.active || old.tabLoading !== row.tabLoading)
                    tabModel.set(i, row)
            } else {
                tabModel.append(row)
            }
        }
        while (tabModel.count > list.length) tabModel.remove(tabModel.count - 1)
    }

    Connections {
        target: ipc
        function onBrowserActivity() { panel.agentActive = true; idle.restart() }
        function onRunningChanged() { if (!ipc.running) panel.agentActive = false }
        function onBrowserImageChanged() { ghost.release() }
    }
    Timer { id: idle; interval: 4000; onTriggered: panel.agentActive = false }
    // A safety net; loads, addresses and titles arrive as events.
    Timer {
        interval: panel.wantStream ? 4000 : (panel.loading ? 600 : 1500)
        repeat: true
        running: panel.onScreen && panel.running
        onTriggered: ipc.browserPoll()
    }
    // Tell the browser how large the pane is and how dense its pixels are, once resizing settles.
    Timer {
        id: resizeTimer
        interval: 160
        onTriggered: {
            if (!panel.visible || viewport.width < 40 || viewport.height < 40) return
            ipc.browserResize(Math.round(viewport.width / panel.zoom), Math.round(viewport.height / panel.zoom), panel.dpr * panel.zoom)
        }
    }
    onZoomChanged: resizeTimer.restart()
    onDprChanged: resizeTimer.restart()
    onVisibleChanged: if (visible) resizeTimer.restart()
    onRunningChanged: if (running) resizeTimer.restart()

    ColumnLayout {
        anchors.fill: parent
        spacing: 0

        // ---- Tab strip
        Rectangle {
            Layout.fillWidth: true
            Layout.preferredHeight: 40
            color: Theme.bg
            RowLayout {
                anchors.fill: parent
                anchors.leftMargin: 6
                anchors.rightMargin: 6
                anchors.topMargin: 6
                spacing: 0
                Repeater {
                    id: tabRepeater
                    model: tabModel
                    delegate: BrowserTab {
                        required property int index
                        required property var model
                        Layout.fillWidth: true
                        Layout.fillHeight: true
                        Layout.maximumWidth: 220
                        Layout.minimumWidth: 64
                        tabId: model.tabId
                        title: model.title
                        url: model.url
                        favicon: model.favicon
                        current: model.active
                        loading: model.tabLoading || (model.active && panel.loading)
                        closable: panel.running
                        agent: model.active && panel.agentActive
                        nextHighlighted: index + 1 < panel.tabs.length && panel.tabs[index + 1].active === true
                        onActivated: panel.switchTo(model.tabId)
                        onCloseRequested: panel.closeTab(model.tabId)
                    }
                }
                IconButton {
                    Layout.alignment: Qt.AlignVCenter
                    Layout.leftMargin: 4
                    Layout.bottomMargin: 4
                    implicitWidth: 28
                    implicitHeight: 28
                    icon: "plus"
                    iconSize: 15
                    tip: panel.tr("NewTab", "New tab") + (panel.mac ? "  ⌘T" : "  Ctrl+T")
                    onClicked: panel.newTab()
                }
                Item { Layout.fillWidth: true; Layout.minimumWidth: 0 }
            }
        }

        // ---- Toolbar
        Rectangle {
            Layout.fillWidth: true
            Layout.preferredHeight: 46
            color: Theme.card
            RowLayout {
                anchors.fill: parent
                anchors.leftMargin: 8
                anchors.rightMargin: 8
                spacing: 2
                IconButton {
                    objectName: "browserBack"
                    icon: "arrow-left"
                    iconSize: 16
                    enabled: panel.frame.canGoBack === true
                    opacity: enabled ? 1 : 0.32
                    tip: panel.tr("Back", "Back") + (panel.mac ? "  ⌘[" : "  Alt+←")
                    onClicked: ipc.browserBack()
                }
                IconButton {
                    icon: "arrow-right"
                    iconSize: 16
                    enabled: panel.frame.canGoForward === true
                    opacity: enabled ? 1 : 0.32
                    tip: panel.tr("Forward", "Forward") + (panel.mac ? "  ⌘]" : "  Alt+→")
                    onClicked: ipc.browserForward()
                }
                IconButton {
                    icon: panel.loading ? "x" : "rotate-cw"
                    iconSize: panel.loading ? 16 : 15
                    enabled: panel.running && !panel.blank
                    opacity: enabled ? 1 : 0.32
                    tip: panel.loading ? panel.tr("StopLoading", "Stop") + "  Esc"
                                       : panel.tr("Reload", "Reload") + (panel.mac ? "  ⌘R" : "  Ctrl+R")
                    onClicked: panel.reloadOrStop()
                }

                // Address bar
                Rectangle {
                    id: addressBox
                    Layout.fillWidth: true
                    Layout.leftMargin: 4
                    Layout.rightMargin: 4
                    Layout.preferredHeight: 32
                    radius: 10
                    color: address.activeFocus ? Theme.input : (addressHover.hovered ? Theme.active : Theme.hover)
                    border.width: 1
                    border.color: address.activeFocus ? Theme.accent : "transparent"
                    Behavior on color { ColorAnimation { duration: Theme.motionFast } }
                    Behavior on border.color { ColorAnimation { duration: Theme.motionFast } }
                    HoverHandler { id: addressHover; cursorShape: Qt.IBeamCursor }

                    readonly property bool secure: /^https:\/\//i.test(panel.url)
                    readonly property bool local: panel.isLocal(panel.url)
                    readonly property bool insecure: /^http:\/\//i.test(panel.url) && !local

                    // Security: lock for https, a warning for plain http, a server for local pages.
                    Rectangle {
                        id: badge
                        anchors.left: parent.left
                        anchors.leftMargin: 4
                        anchors.verticalCenter: parent.verticalCenter
                        height: 24
                        width: badgeRow.implicitWidth + 14
                        radius: 7
                        color: badgeArea.containsMouse ? Theme.active : (addressBox.insecure ? Theme.warningSoft : "transparent")
                        visible: !address.activeFocus || panel.blank
                        Row {
                            id: badgeRow
                            anchors.centerIn: parent
                            spacing: 5
                            Icon {
                                anchors.verticalCenter: parent.verticalCenter
                                name: panel.blank ? "search" : (addressBox.secure ? "lock" : (addressBox.local ? "server" : "alert-triangle"))
                                size: 13
                                color: addressBox.insecure ? Theme.warning : Theme.textDim
                            }
                            Text {
                                anchors.verticalCenter: parent.verticalCenter
                                visible: !panel.blank && addressBox.insecure && addressBox.width > 300
                                text: panel.tr("NotSecure", "Not secure")
                                color: Theme.warning
                                font.family: Theme.sans
                                font.pixelSize: 12
                                font.weight: Font.Medium
                            }
                        }
                        MouseArea {
                            id: badgeArea
                            anchors.fill: parent
                            hoverEnabled: true
                            enabled: !panel.blank
                        }
                        ToolTip.visible: badgeArea.containsMouse
                        ToolTip.delay: 300
                        ToolTip.text: addressBox.secure ? panel.tr("ConnectionSecure", "Connection is secure (HTTPS)")
                                      : addressBox.local ? panel.tr("ConnectionLocal", "A server on this computer")
                                      : panel.tr("ConnectionInsecure", "Not secure: this page is sent without encryption (HTTP)")
                    }
                    TextField {
                        id: address
                        objectName: "browserAddress"
                        anchors.fill: parent
                        anchors.leftMargin: (address.activeFocus && !panel.blank) ? 10 : badge.width + 1
                        anchors.rightMargin: zoomChip.visible ? zoomChip.width + 12 : 10
                        background: null
                        // While it is not being edited, the address is drawn below (host bright, the rest dim).
                        color: activeFocus ? Theme.text : "transparent"
                        placeholderText: activeFocus || panel.blank ? panel.tr("BrowserAddress", "Search or enter a web address") : ""
                        placeholderTextColor: Theme.textDim
                        selectionColor: Theme.accent
                        selectedTextColor: "white"
                        selectByMouse: true
                        font.family: Theme.sans
                        font.pixelSize: 13
                        verticalAlignment: TextInput.AlignVCenter
                        text: panel.blank ? "" : panel.url
                        inputMethodHints: Qt.ImhUrlCharactersOnly | Qt.ImhNoPredictiveText
                        onAccepted: panel.go(text)
                        Keys.onEscapePressed: {
                            text = panel.blank ? "" : panel.url
                            viewport.forceActiveFocus()
                        }
                        onActiveFocusChanged: if (!activeFocus) text = panel.blank ? "" : panel.url
                        Connections {
                            target: panel
                            function onUrlChanged() {
                                if (!address.activeFocus) address.text = panel.blank ? "" : panel.url
                            }
                        }
                    }
                    // The address at rest: scheme and path dim, the site itself bright.
                    Text {
                        id: pretty
                        anchors.left: address.left
                        anchors.right: address.right
                        anchors.leftMargin: address.leftPadding
                        anchors.verticalCenter: parent.verticalCenter
                        visible: !address.activeFocus && !panel.blank
                        elide: Text.ElideRight
                        textFormat: Text.StyledText
                        font.family: Theme.sans
                        font.pixelSize: 13
                        color: Theme.textDim
                        function esc(s) { return s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;") }
                        text: {
                            const m = panel.url.match(/^([a-z]+:\/\/)([^\/?#]*)(.*)$/i)
                            if (!m) return esc(panel.url)
                            const scheme = /^https:/i.test(m[1]) ? "" : esc(m[1])
                            const rest = m[3] === "/" ? "" : esc(m[3])
                            return scheme + "<font color='" + Theme.text + "'>" + esc(m[2]) + "</font>" + rest
                        }
                    }
                    // A first click selects the whole address, ready to type over.
                    MouseArea {
                        anchors.fill: address
                        visible: !address.activeFocus
                        cursorShape: Qt.IBeamCursor
                        onPressed: panel.focusAddress()
                    }
                    // Zoom, shown when it is not 100 %
                    Rectangle {
                        id: zoomChip
                        visible: panel.zoom !== 1
                        anchors.right: parent.right
                        anchors.rightMargin: 5
                        anchors.verticalCenter: parent.verticalCenter
                        width: zoomText.implicitWidth + 14
                        height: 22
                        radius: 7
                        color: zoomArea.containsMouse ? Theme.active : Theme.accentSoft
                        Text {
                            id: zoomText
                            anchors.centerIn: parent
                            text: Math.round(panel.zoom * 100) + "%"
                            color: Theme.accentSecondary
                            font.family: Theme.sans
                            font.pixelSize: 11
                            font.weight: Font.Medium
                        }
                        MouseArea {
                            id: zoomArea
                            anchors.fill: parent
                            hoverEnabled: true
                            cursorShape: Qt.PointingHandCursor
                            onClicked: panel.setZoom(1)
                        }
                        ToolTip.visible: zoomArea.containsMouse
                        ToolTip.delay: 500
                        ToolTip.text: panel.tr("ResetZoom", "Reset zoom")
                    }
                }
                IconButton {
                    id: moreButton
                    icon: "more-horizontal"
                    iconSize: 17
                    active: moreMenu.opened
                    tip: panel.tr("BrowserMenu", "Zoom and more")
                    onClicked: moreMenu.opened ? moreMenu.close() : moreMenu.open()
                    Popover {
                        id: moreMenu
                        x: moreButton.width - width
                        y: moreButton.height + 6
                        width: 240
                        contentItem: ColumnLayout {
                            spacing: 2
                            RowLayout {
                                Layout.fillWidth: true
                                Layout.leftMargin: 10
                                Layout.rightMargin: 4
                                Layout.preferredHeight: 38
                                Text { Layout.fillWidth: true; text: panel.tr("Zoom", "Zoom"); color: Theme.text; font.family: Theme.sans; font.pixelSize: 14 }
                                IconButton { icon: "minus"; iconSize: 14; implicitWidth: 28; implicitHeight: 28; onClicked: panel.setZoom(panel.zoom - 0.1) }
                                Text {
                                    Layout.preferredWidth: 42
                                    horizontalAlignment: Text.AlignHCenter
                                    text: Math.round(panel.zoom * 100) + "%"
                                    color: Theme.textSecondary
                                    font.family: Theme.sans
                                    font.pixelSize: 13
                                }
                                IconButton { icon: "plus"; iconSize: 14; implicitWidth: 28; implicitHeight: 28; onClicked: panel.setZoom(panel.zoom + 0.1) }
                            }
                            MenuDivider {}
                            MenuRow {
                                icon: "external-link"
                                label: panel.tr("OpenInBrowser", "Open in your browser")
                                enabledRow: panel.running && !panel.blank
                                onTriggered: { moreMenu.close(); Qt.openUrlExternally(panel.url) }
                            }
                            MenuRow {
                                icon: "copy"
                                label: panel.tr("CopyAddress", "Copy address")
                                enabledRow: panel.running && !panel.blank
                                onTriggered: { moreMenu.close(); ipc.copyText(panel.url) }
                            }
                            MenuRow {
                                icon: "settings"
                                label: panel.tr("BrowserSettings", "Browser settings")
                                onTriggered: { moreMenu.close(); ipc.panelRequested("settings:browser") }
                            }
                            MenuDivider {}
                            MenuRow {
                                icon: "x-circle"
                                label: panel.tr("StopBrowser", "Close browser")
                                enabledRow: panel.running
                                onTriggered: { moreMenu.close(); ipc.browserClose() }
                            }
                        }
                    }
                }
            }

            // Loading bar: follows the browser's own load events and creeps on between them.
            Item {
                id: progress
                anchors.left: parent.left
                anchors.right: parent.right
                anchors.bottom: parent.bottom
                height: 2
                property real value: 0
                opacity: 0
                Rectangle {
                    width: parent.width * progress.value
                    height: parent.height
                    radius: 1
                    gradient: Gradient {
                        orientation: Gradient.Horizontal
                        GradientStop { position: 0; color: Qt.rgba(Theme.accent.r, Theme.accent.g, Theme.accent.b, 0.55) }
                        GradientStop { position: 1; color: Theme.accentSecondary }
                    }
                    Behavior on width { NumberAnimation { duration: Theme.reduceMotion ? 0 : 260; easing.type: Easing.OutCubic } }
                }
                states: State {
                    name: "loading"
                    when: panel.loading
                    PropertyChanges { target: progress; opacity: 1 }
                }
                transitions: [
                    Transition { to: "loading"; NumberAnimation { property: "opacity"; duration: 80 } },
                    Transition {
                        from: "loading"
                        SequentialAnimation {
                            ScriptAction { script: progress.value = 1 }
                            PauseAnimation { duration: 260 }
                            NumberAnimation { property: "opacity"; duration: 320 }
                            ScriptAction { script: progress.value = 0 }
                        }
                    }
                ]
                Connections {
                    target: ipc
                    function onBrowserLoadChanged() {
                        if (ipc.browserLoading) progress.value = Math.max(progress.value, Math.min(0.95, ipc.browserProgress))
                    }
                }
                Timer {
                    interval: 220
                    repeat: true
                    running: panel.loading
                    onTriggered: progress.value = Math.max(progress.value, Math.min(0.92, progress.value + (0.92 - progress.value) * 0.07))
                    onRunningChanged: if (running) progress.value = Math.max(0.08, ipc.browserProgress < 1 ? ipc.browserProgress : 0.08)
                }
            }
            Rectangle { anchors.bottom: parent.bottom; width: parent.width; height: 1; color: Theme.borderSubtle; visible: progress.opacity === 0 }
        }

        // ---- Page
        Item {
            id: viewport
            objectName: "browserViewport"
            Layout.fillWidth: true
            Layout.fillHeight: true
            focus: true
            activeFocusOnTab: true
            clip: true
            onWidthChanged: resizeTimer.restart()
            onHeightChanged: resizeTimer.restart()

            Rectangle { anchors.fill: parent; color: shot.visible ? "white" : Theme.card }

            // The live picture, in device pixels, shown at the pane's logical size: one image
            // pixel per screen pixel.
            Image {
                id: shot
                visible: panel.running && !panel.blank && source.toString().length > 0
                anchors.fill: parent
                source: ipc.browserImage
                fillMode: Image.PreserveAspectFit
                horizontalAlignment: Image.AlignLeft
                verticalAlignment: Image.AlignTop
                // Frames are decoded already (image://browser), so loading is instant; and should
                // one ever take a moment, the last frame stays up instead of a blank page.
                asynchronous: false
                retainWhileLoading: true
                cache: false
                smooth: true
                mipmap: panel.zoom * panel.dpr < 1
                opacity: visible ? 1 : 0
                Behavior on opacity { NumberAnimation { duration: Theme.motionBase; easing.type: Theme.easeOut } }
            }
            // The previous tab's picture, faded out once the new tab's first frame is in.
            Image {
                id: ghost
                anchors.fill: parent
                fillMode: Image.PreserveAspectFit
                horizontalAlignment: Image.AlignLeft
                verticalAlignment: Image.AlignTop
                cache: false
                smooth: true
                visible: opacity > 0
                opacity: 0
                property bool waiting: false
                function hold() {
                    if (!shot.visible) return
                    source = ""
                    source = shot.source
                    opacity = 1
                    waiting = true
                    ghostTimeout.restart()
                }
                function release() {
                    if (!waiting) return
                    waiting = false
                    fadeGhost.restart()
                }
                NumberAnimation { id: fadeGhost; target: ghost; property: "opacity"; to: 0; duration: 160; easing.type: Easing.OutCubic }
                Timer { id: ghostTimeout; interval: 700; onTriggered: ghost.release() }
            }

            // The page gets real mouse events: hover menus, drag to select, double-click a word.
            MouseArea {
                id: pageMouse
                anchors.fill: parent
                enabled: shot.visible
                hoverEnabled: true
                acceptedButtons: Qt.LeftButton | Qt.RightButton | Qt.MiddleButton | Qt.BackButton | Qt.ForwardButton
                cursorShape: {
                    switch (ipc.browserCursor) {
                    case "pointer": return Qt.PointingHandCursor
                    case "text": case "vertical-text": return Qt.IBeamCursor
                    case "wait": return Qt.WaitCursor
                    case "progress": return Qt.BusyCursor
                    case "crosshair": return Qt.CrossCursor
                    case "move": case "all-scroll": return Qt.SizeAllCursor
                    case "grab": return Qt.OpenHandCursor
                    case "grabbing": return Qt.ClosedHandCursor
                    case "not-allowed": case "no-drop": return Qt.ForbiddenCursor
                    case "help": return Qt.WhatsThisCursor
                    case "ew-resize": case "col-resize": case "e-resize": case "w-resize": return Qt.SizeHorCursor
                    case "ns-resize": case "row-resize": case "n-resize": case "s-resize": return Qt.SizeVerCursor
                    case "nwse-resize": case "nw-resize": case "se-resize": return Qt.SizeFDiagCursor
                    case "nesw-resize": case "ne-resize": case "sw-resize": return Qt.SizeBDiagCursor
                    default: return Qt.ArrowCursor
                    }
                }
                property int clickCount: 0
                property double lastPress: 0
                property real lastX: 0
                property real lastY: 0
                function pageX(x) { return x * (panel.frame.width || 1280) / Math.max(1, shot.paintedWidth) }
                function pageY(y) { return y * (panel.frame.height || 800) / Math.max(1, shot.paintedHeight) }
                function buttonName(b) { return b === Qt.RightButton ? "right" : (b === Qt.MiddleButton ? "middle" : "left") }
                function heldMask() {
                    let mask = 0
                    if (pressedButtons & Qt.LeftButton) mask |= 1
                    if (pressedButtons & Qt.RightButton) mask |= 2
                    if (pressedButtons & Qt.MiddleButton) mask |= 4
                    return mask
                }
                onPressed: (mouse) => {
                    viewport.forceActiveFocus()
                    // The mouse's side buttons move through history, as in any browser.
                    if (mouse.button === Qt.BackButton || mouse.button === Qt.ForwardButton) {
                        if (mouse.button === Qt.BackButton && panel.frame.canGoBack === true) ipc.browserBack()
                        if (mouse.button === Qt.ForwardButton && panel.frame.canGoForward === true) ipc.browserForward()
                        return
                    }
                    // Double and triple clicks: count presses close in time and place.
                    const now = Date.now()
                    const near = Math.abs(mouse.x - lastX) < 5 && Math.abs(mouse.y - lastY) < 5
                    clickCount = (now - lastPress < Qt.styleHints.mouseDoubleClickInterval && near) ? Math.min(clickCount + 1, 3) : 1
                    lastPress = now
                    lastX = mouse.x
                    lastY = mouse.y
                    ipc.browserMouse("down", pageX(mouse.x), pageY(mouse.y), buttonName(mouse.button), heldMask(), clickCount, panel.modifiers(mouse.modifiers))
                }
                onReleased: (mouse) => {
                    if (mouse.button === Qt.BackButton || mouse.button === Qt.ForwardButton) return
                    ipc.browserMouse("up", pageX(mouse.x), pageY(mouse.y), buttonName(mouse.button), heldMask(), clickCount, panel.modifiers(mouse.modifiers))
                }
                onPositionChanged: (mouse) => {
                    const held = heldMask()
                    ipc.browserMouse("move", pageX(mouse.x), pageY(mouse.y), held & 1 ? "left" : (held & 2 ? "right" : (held & 4 ? "middle" : "none")),
                                     held, 0, panel.modifiers(mouse.modifiers))
                }
                // Leaving the pane ends hover effects on the page.
                onExited: if (pressedButtons === 0) ipc.browserMouse("move", -1, -1, "none", 0, 0, 0)
                onWheel: (wheel) => {
                    if (wheel.modifiers & Qt.ControlModifier) {
                        panel.setZoom(panel.zoom + (wheel.angleDelta.y > 0 ? 0.1 : -0.1))
                    } else {
                        const dy = wheel.pixelDelta.y !== 0 ? -wheel.pixelDelta.y : -wheel.angleDelta.y
                        const dx = wheel.pixelDelta.x !== 0 ? -wheel.pixelDelta.x : -wheel.angleDelta.x
                        ipc.browserWheel(pageX(wheel.x), pageY(wheel.y), dy, dx, panel.modifiers(wheel.modifiers))
                    }
                    wheel.accepted = true
                }
            }

            // Editing keys go to the page even when the app has a shortcut for them.
            Keys.onShortcutOverride: (event) => {
                const primary = event.modifiers & Qt.ControlModifier
                const editing = [Qt.Key_A, Qt.Key_C, Qt.Key_V, Qt.Key_X, Qt.Key_Z, Qt.Key_Y,
                                 Qt.Key_Left, Qt.Key_Right, Qt.Key_Up, Qt.Key_Down, Qt.Key_Home, Qt.Key_End,
                                 Qt.Key_Backspace, Qt.Key_Delete].indexOf(event.key) >= 0
                if (primary && editing && shot.visible) event.accepted = true
            }
            Keys.onPressed: (event) => {
                if (!shot.visible) return
                const mods = panel.modifiers(event.modifiers)
                const primary = (event.modifiers & Qt.ControlModifier) && !(event.modifiers & Qt.AltModifier)
                if (primary) {
                    let handled = true
                    if (event.key === Qt.Key_C) ipc.browserCopy()
                    else if (event.key === Qt.Key_X) ipc.browserCut()
                    else if (event.key === Qt.Key_V) ipc.browserPaste()
                    else if (event.key === Qt.Key_A) ipc.browserSelectAll()
                    else if (event.key === Qt.Key_Z) ipc.browserKey("z", "", mods)
                    else if (event.key === Qt.Key_Y) ipc.browserKey("y", "", mods)
                    else handled = false
                    if (handled) { event.accepted = true; return }
                }
                if (event.key === Qt.Key_Escape && panel.loading) {
                    ipc.browserStop()
                    event.accepted = true
                    return
                }
                const names = {}
                names[Qt.Key_Return] = "enter"; names[Qt.Key_Enter] = "enter"
                names[Qt.Key_Backspace] = "backspace"; names[Qt.Key_Delete] = "delete"
                names[Qt.Key_Tab] = "tab"; names[Qt.Key_Backtab] = "tab"; names[Qt.Key_Escape] = "escape"
                names[Qt.Key_Up] = "arrowup"; names[Qt.Key_Down] = "arrowdown"
                names[Qt.Key_Left] = "arrowleft"; names[Qt.Key_Right] = "arrowright"
                names[Qt.Key_PageUp] = "pageup"; names[Qt.Key_PageDown] = "pagedown"
                names[Qt.Key_Home] = "home"; names[Qt.Key_End] = "end"
                if (names[event.key] !== undefined) {
                    ipc.browserKey(names[event.key], "", mods | (event.key === Qt.Key_Backtab ? 8 : 0))
                    event.accepted = true
                    return
                }
                // Text: plain keys and Shift; Option on macOS; AltGr (Ctrl+Alt) elsewhere.
                const ctrl = (event.modifiers & Qt.ControlModifier) !== 0
                const alt = (event.modifiers & Qt.AltModifier) !== 0
                const meta = (event.modifiers & Qt.MetaModifier) !== 0
                const typing = panel.mac ? (!ctrl && !meta) : ((!ctrl && !alt && !meta) || (ctrl && alt))
                if (typing && event.text.length > 0 && event.text.charCodeAt(0) >= 32) {
                    ipc.browserKey("", event.text, mods & 8)
                    event.accepted = true
                }
            }

            // New tab page, browser off, or no browser installed.
            BrowserStartPage {
                id: startPage
                anchors.fill: parent
                visible: panel.blank && !starting.visible
                mode: !panel.enabledInSettings ? "off" : (!panel.detected ? "missing" : "ready")
                onOpenRequested: (url) => panel.go(url)
            }

            // Starting the browser before the first picture
            Column {
                id: starting
                // Starting the browser, or a page whose first live frame is on its way.
                visible: !shot.visible && ((ipc.browserBusy && (!panel.running || !panel.blank)) || (panel.running && !panel.blank))
                anchors.centerIn: parent
                spacing: 14
                Item {
                    anchors.horizontalCenter: parent.horizontalCenter
                    width: 30
                    height: 30
                    Icon {
                        id: startSpinner
                        anchors.fill: parent
                        name: "loader"
                        size: 30
                        color: Theme.accentSecondary
                        RotationAnimator on rotation { running: starting.visible; from: 0; to: 360; duration: 1000; loops: Animation.Infinite }
                    }
                }
                Text {
                    anchors.horizontalCenter: parent.horizontalCenter
                    text: panel.running ? panel.tr("BrowserLoading", "Loading…") : panel.tr("BrowserStarting", "Starting the browser…")
                    color: Theme.textDim
                    font.family: Theme.sans
                    font.pixelSize: 13
                }
            }

            // The agent is driving: a soft accent frame and a badge that gets out of the way.
            Rectangle {
                anchors.fill: parent
                visible: opacity > 0
                opacity: panel.agentActive && shot.visible ? 1 : 0
                Behavior on opacity { NumberAnimation { duration: Theme.motionBase } }
                color: "transparent"
                border.width: 2
                border.color: Qt.rgba(Theme.accent.r, Theme.accent.g, Theme.accent.b, glow.value)
                QtObject { id: glow; property real value: 0.8 }
                SequentialAnimation {
                    running: panel.agentActive && shot.visible
                    loops: Animation.Infinite
                    NumberAnimation { target: glow; property: "value"; from: 0.85; to: 0.3; duration: 1100; easing.type: Easing.InOutSine }
                    NumberAnimation { target: glow; property: "value"; from: 0.3; to: 0.85; duration: 1100; easing.type: Easing.InOutSine }
                }
            }
            Rectangle {
                id: agentBadge
                visible: opacity > 0
                opacity: panel.agentActive && shot.visible ? (badgeHover.hovered ? 0.18 : 1) : 0
                Behavior on opacity { NumberAnimation { duration: Theme.motionBase } }
                anchors.horizontalCenter: parent.horizontalCenter
                anchors.bottom: parent.bottom
                anchors.bottomMargin: 18
                height: 32
                width: badgeContent.implicitWidth + 28
                radius: 16
                color: Qt.rgba(0.06, 0.05, 0.09, 0.9)
                border.width: 1
                border.color: Qt.rgba(Theme.accent.r, Theme.accent.g, Theme.accent.b, 0.45)
                HoverHandler { id: badgeHover }
                Row {
                    id: badgeContent
                    anchors.centerIn: parent
                    spacing: 9
                    Item {
                        width: 10
                        height: 10
                        anchors.verticalCenter: parent.verticalCenter
                        Rectangle {
                            id: pulse
                            anchors.centerIn: parent
                            width: 10
                            height: 10
                            radius: 5
                            color: Theme.accent
                            opacity: 0.35
                            SequentialAnimation on scale {
                                running: agentBadge.visible
                                loops: Animation.Infinite
                                NumberAnimation { from: 1; to: 1.9; duration: 900; easing.type: Easing.OutCubic }
                                NumberAnimation { to: 1; duration: 0 }
                            }
                        }
                        Rectangle { anchors.centerIn: parent; width: 7; height: 7; radius: 3.5; color: Theme.accentSecondary }
                    }
                    Text {
                        anchors.verticalCenter: parent.verticalCenter
                        text: panel.tr("AgentBrowsing", "Serika is browsing")
                        color: "white"
                        font.family: Theme.sans
                        font.pixelSize: 12
                        font.weight: Font.Medium
                    }
                }
            }

            // Error for this page
            Rectangle {
                visible: ipc.browserError.length > 0 && ipc.browserError !== panel.dismissedError
                anchors.left: parent.left
                anchors.right: parent.right
                anchors.top: parent.top
                anchors.margins: 10
                implicitHeight: errorRow.implicitHeight + 16
                radius: 10
                color: Theme.raised
                border.width: 1
                border.color: Qt.rgba(Theme.danger.r, Theme.danger.g, Theme.danger.b, 0.5)
                RowLayout {
                    id: errorRow
                    anchors.fill: parent
                    anchors.margins: 8
                    anchors.leftMargin: 12
                    spacing: 10
                    Icon { name: "alert-circle"; size: 16; color: Theme.danger }
                    Text {
                        Layout.fillWidth: true
                        wrapMode: Text.WordWrap
                        text: ipc.browserError
                        color: Theme.text
                        font.family: Theme.sans
                        font.pixelSize: 12
                    }
                    ChipButton {
                        visible: panel.lastAddress.length > 0
                        text: panel.tr("TryAgain", "Try again")
                        onClicked: { panel.dismissedError = ipc.browserError; panel.go(panel.lastAddress) }
                    }
                    IconButton { icon: "x"; iconSize: 13; implicitWidth: 24; implicitHeight: 24; onClicked: panel.dismissedError = ipc.browserError }
                }
            }
        }
    }

    // ---- Shortcuts, as each platform's browsers have them. In Qt key strings "Ctrl" is the
    // Command key on macOS, so "Ctrl+L" is ⌘L there.
    readonly property bool focusInside: activeFocus
    readonly property var keys: mac
        ? { address: ["Ctrl+L"], reload: ["Ctrl+R"], newTab: ["Ctrl+T"], close: ["Ctrl+W"],
            back: ["Ctrl+["], forward: ["Ctrl+]"] }
        : { address: ["Ctrl+L", "Alt+D", "F6"], reload: ["Ctrl+R", "F5"], newTab: ["Ctrl+T"], close: ["Ctrl+W", "Ctrl+F4"],
            back: ["Alt+Left"], forward: ["Alt+Right"] }
    Shortcut {
        enabled: panel.visible && panel.running
        sequences: panel.keys.address
        onActivated: panel.focusAddress()
    }
    Shortcut {
        enabled: panel.visible && panel.focusInside && panel.running && !panel.blank
        sequences: panel.keys.reload
        onActivated: ipc.browserReload()
    }
    Shortcut {
        enabled: panel.visible
        sequences: panel.keys.newTab
        onActivated: panel.newTab()
    }
    Shortcut {
        enabled: panel.visible && panel.focusInside && panel.running
        sequences: panel.keys.close
        onActivated: panel.closeTab(panel.activeTabId())
    }
    Shortcut {
        // Only on the page: in the address bar Alt/Option+arrows move by word.
        enabled: panel.visible && viewport.activeFocus && panel.frame.canGoBack === true
        sequences: panel.keys.back
        onActivated: ipc.browserBack()
    }
    Shortcut {
        enabled: panel.visible && viewport.activeFocus && panel.frame.canGoForward === true
        sequences: panel.keys.forward
        onActivated: ipc.browserForward()
    }
    Shortcut {
        enabled: panel.visible && panel.focusInside
        sequences: ["Ctrl+=", "Ctrl++"]
        onActivated: panel.setZoom(panel.zoom + 0.1)
    }
    Shortcut {
        enabled: panel.visible && panel.focusInside
        sequence: "Ctrl+-"
        onActivated: panel.setZoom(panel.zoom - 0.1)
    }
    Shortcut {
        enabled: panel.visible && panel.focusInside
        sequence: "Ctrl+0"
        onActivated: panel.setZoom(1)
    }
}
