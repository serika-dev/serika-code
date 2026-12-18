import QtQuick
import QtQuick.Controls

ApplicationWindow {
    id: win
    visible: true
    width: 1420
    height: 880
    // Small enough that a half-screen snap still fits on a laptop, including
    // one whose display scaling makes the work area well under 1000px wide.
    minimumWidth: 400
    minimumHeight: 320
    // Frameless with our own title bar on Windows and Linux. macOS keeps its native frame
    // (traffic lights, resizing, full screen) with a transparent title bar (windowchrome_mac.mm).
    readonly property bool nativeFrame: winChrome.nativeTitleBar
    flags: nativeFrame ? Qt.Window : (Qt.Window | Qt.FramelessWindowHint)
    color: Theme.bg
    title: "Serika Code"
    // "Keep running in the background": the close button hides the window (tray) instead.
    onClosing: (close) => { if (keepAlive.closeToBackground()) close.accepted = false }

    readonly property bool maximized: visibility === Window.Maximized
    readonly property var prefs: ipc.ui

    // The authored size is for a desktop monitor. Shrink it once so a smaller
    // screen can still snap and restore the window instead of opening past the edges.
    function fitOnScreen() {
        const area = win.screen ? win.screen.availableGeometry : null
        if (!area || area.width < 200) return
        if (width > area.width - 24) width = Math.max(minimumWidth, area.width - 24)
        if (height > area.height - 24) height = Math.max(minimumHeight, area.height - 24)
    }
    Component.onCompleted: {
        syncPage()
        winChrome.setTheme(Theme.bg, !Theme.light)
        if (!fixedFrame) Qt.callLater(fitOnScreen)
    }

    // Saved appearance preferences drive the theme. --theme and --preset are for screenshots.
    readonly property string presetId: {
        if (startPreset.length > 0) return startPreset
        if (forcedTheme.length > 0) return forcedTheme === "light" ? "serika-light" : "serika-dark"
        if (prefs.themePreset) return prefs.themePreset
        return ipc.theme === "light" ? "serika-light" : "serika-dark"
    }
    Binding { target: Theme; property: "preset"; value: win.presetId }
    Binding { target: Theme; property: "accentOverride"; value: win.prefs.accent ? win.prefs.accent : "" }
    Binding { target: Theme; property: "chatSize"; value: win.prefs.chatSize ? win.prefs.chatSize : "medium" }
    Binding { target: Theme; property: "density"; value: win.prefs.density ? win.prefs.density : "comfortable" }
    Binding { target: Theme; property: "chatWidth"; value: win.prefs.chatWidth ? win.prefs.chatWidth : "default" }
    Binding { target: Theme; property: "reduceMotion"; value: win.prefs.reduceMotion === true }
    Binding { target: Theme; property: "systemDark"; value: Qt.styleHints.colorScheme !== Qt.ColorScheme.Light }
    // The parts the system draws (the macOS title bar and traffic lights) follow the theme too.
    readonly property string chromeTheme: Theme.bg + (Theme.light ? "/light" : "/dark")
    onChromeThemeChanged: winChrome.setTheme(Theme.bg, !Theme.light)

    // Which page the window wants to show. "pending": signed in, but the app is still loading
    // (its first lists, or the page itself); whatever is on screen stays until it is ready.
    readonly property string target: {
        if (startPage === "login") return "login"
        if (startPage === "splash") return "loading"
        if (startPage === "error") return "error"
        if (ipc.bridgeError.length > 0) return "error"
        if (!ipc.accountLoaded) return "loading"
        if (!ipc.signedIn) return "login"
        if (!ipc.workspaceReady || shellLoader.status !== Loader.Ready) return "pending"
        return "app"
    }
    property string page: "loading"
    // The account was there before the agent went away: the app was open.
    property bool everOpened: false
    function syncPage() {
        page = target === "pending" ? (page === "login" ? "login" : "loading") : target
        if (page === "app") everOpened = true
    }
    onTargetChanged: syncPage()

    // Drag strip. It sits under the pages, so buttons and menus on top still win.
    Item {
        id: dragStrip
        z: -1
        anchors.top: parent.top
        anchors.left: parent.left
        anchors.right: parent.right
        height: 36
        DragHandler {
            target: null
            onActiveChanged: if (active) win.startSystemMove()
        }
        TapHandler {
            acceptedButtons: Qt.LeftButton
            onDoubleTapped: win.maximized ? win.showNormal() : win.showMaximized()
        }
    }

    // The pages: splash, sign-in and the app. They cross-fade into each other over Theme.bg,
    // the one arriving settling from slightly small, the one leaving easing away, so start-up,
    // signing in and signing out read as one continuous motion.
    component PageLayer: Item {
        property bool current: false
        property real leaveScale: 0.985
        anchors.fill: parent
        opacity: current ? 1 : 0
        scale: current ? 1 : leaveScale
        visible: opacity > 0.001
        enabled: current
        Behavior on opacity { NumberAnimation { duration: Theme.motionSlow; easing.type: Theme.easeOut } }
        Behavior on scale { NumberAnimation { duration: Theme.reduceMotion ? 0 : Theme.motionSlow + 120; easing.type: Theme.easeEmphasis } }
    }

    PageLayer {
        id: splashLayer
        current: win.page === "loading" || win.page === "error"
        // The splash moves toward you as it goes, as if the app opened through it.
        leaveScale: 1.04
        Splash {
            anchors.fill: parent
            error: win.page === "error"
                   ? (ipc.bridgeError.length > 0 ? ipc.bridgeError
                      : "serika ipc exited with code 101\nthread 'main' panicked at crates/serika-runtime/src/sessions.rs:88:\ndatabase is locked")
                   : ""
            lostConnection: win.everOpened
            stage: startPage === "splash" ? "models" : ipc.startupStage
            progress: startPage === "splash" ? 0.62 : ipc.startupProgress
            onRetryRequested: ipc.restartBridge()
        }
    }
    PageLayer {
        id: loginLayer
        current: win.page === "login"
        Loader {
            anchors.fill: parent
            active: loginLayer.current || loginLayer.visible
            sourceComponent: Component { LoginPage {} }
        }
    }
    PageLayer {
        id: shellLayer
        current: win.page === "app"
        Loader {
            id: shellLoader
            anchors.fill: parent
            // Built behind the splash as soon as the account is known, while the first lists load.
            // Not asynchronous: incubating ShellPage in the background never finished.
            active: (ipc.accountLoaded && ipc.signedIn && startPage !== "login" && startPage !== "splash" && startPage !== "error")
                    || shellLayer.visible
            sourceComponent: Component { ShellPage {} }
        }
    }

    // Short messages that are not part of a chat (a failed refresh, a provider hint).
    Rectangle {
        id: toast
        property string message: ""
        z: 200
        anchors.horizontalCenter: parent.horizontalCenter
        anchors.bottom: parent.bottom
        anchors.bottomMargin: 28
        width: Math.min(520, parent.width - 48)
        height: toastText.implicitHeight + 24
        radius: 12
        color: Theme.raised
        border.width: 1
        border.color: Theme.border
        opacity: message.length > 0 ? 1 : 0
        visible: opacity > 0
        Behavior on opacity { NumberAnimation { duration: 160 } }
        Row {
            anchors.fill: parent
            anchors.margins: 12
            spacing: 10
            Icon { name: "info"; size: 16; color: Theme.accentSecondary; anchors.verticalCenter: parent.verticalCenter }
            Text {
                id: toastText
                width: parent.width - 30
                anchors.verticalCenter: parent.verticalCenter
                wrapMode: Text.WordWrap
                text: toast.message
                color: Theme.text
                font.family: Theme.sans
                font.pixelSize: 13
            }
        }
        MouseArea { anchors.fill: parent; onClicked: toast.message = "" }
        Timer { id: toastTimer; interval: 6000; onTriggered: toast.message = "" }
        Connections {
            target: ipc
            function onNoticeChanged() {
                toast.message = ipc.notice
                if (ipc.notice.length > 0) toastTimer.restart()
            }
        }
    }

    // "Deleted â€˜â€¦â€™ Â· Undo" / "Settled Â· Undo": a few seconds to take an action back.
    Rectangle {
        id: undoToast
        z: 201
        anchors.horizontalCenter: parent.horizontalCenter
        anchors.bottom: parent.bottom
        anchors.bottomMargin: toast.visible ? toast.height + 40 : 28
        width: undoRow.implicitWidth + 28
        height: 40
        radius: 12
        color: Theme.raised
        border.width: 1
        border.color: Theme.border
        opacity: ipc.undoText.length > 0 ? 1 : 0
        visible: opacity > 0
        scale: ipc.undoText.length > 0 ? 1 : 0.96
        Behavior on opacity { NumberAnimation { duration: Theme.motionFast } }
        Behavior on scale { NumberAnimation { duration: Theme.motionBase; easing.type: Theme.easeEmphasis } }
        Behavior on anchors.bottomMargin { NumberAnimation { duration: Theme.motionBase; easing.type: Theme.easeOut } }
        Row {
            id: undoRow
            anchors.centerIn: parent
            spacing: 12
            Text {
                anchors.verticalCenter: parent.verticalCenter
                text: ipc.undoText
                color: Theme.text
                font.family: Theme.sans
                font.pixelSize: 13
                elide: Text.ElideRight
                width: Math.min(implicitWidth, win.width - 200)
            }
            Rectangle {
                anchors.verticalCenter: parent.verticalCenter
                width: undoLabel.implicitWidth + 18
                height: 26
                radius: 7
                color: undoArea.containsMouse ? Theme.accentSoft : "transparent"
                Text {
                    id: undoLabel
                    anchors.centerIn: parent
                    text: Format.tr(ipc.strings, "Undo", "Undo") + (Qt.platform.os === "osx" ? "  âŒ˜Z" : "  Ctrl+Z")
                    color: Theme.accentSecondary
                    font.family: Theme.sans
                    font.pixelSize: 13
                    font.weight: Font.DemiBold
                }
                MouseArea {
                    id: undoArea
                    anchors.fill: parent
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    onClicked: ipc.undo()
                }
            }
        }
    }
    // Ctrl/âŒ˜Z takes back the last delete or settle while its toast shows (text fields keep their own undo).
    Shortcut {
        sequences: [StandardKey.Undo]
        enabled: ipc.undoText.length > 0 && !(win.activeFocusItem && win.activeFocusItem.hasOwnProperty("cursorPosition"))
        onActivated: ipc.undo()
    }

    // Serika Pilot: the overlay over the controlled screen and the floating control pill.
    PilotLayer { host: win }

    TitleBar {
        z: 100
        visible: !win.nativeFrame
        anchors.top: parent.top
        anchors.right: parent.right
        host: win
    }

    // The macOS menu bar (Serika Code, Edit, Window). Only macOS builds include MacMenuBar.qml.
    Loader {
        id: macMenu
        active: Qt.platform.os === "osx"
        source: active ? "MacMenuBar.qml" : ""
    }
    Connections {
        target: macMenu.item
        ignoreUnknownSignals: true
        function onAboutRequested() { win.openSettingsTab("about") }
        function onSettingsRequested() { win.openSettingsTab("general") }
        function onNewChatRequested() { if (shellLoader.item && win.page === "app") shellLoader.item.newChat() }
        function onQuitRequested() { Qt.quit() }
        function onMinimizeRequested() { win.showMinimized() }
        function onZoomRequested() { win.maximized ? win.showNormal() : win.showMaximized() }
        function onFullScreenRequested() { win.visibility === Window.FullScreen ? win.showNormal() : win.showFullScreen() }
        function onCloseRequested() { win.close() }
        function onKeyRequested(key, modifiers) { winChrome.sendKey(key, modifiers) }
    }
    function openSettingsTab(tab) {
        if (shellLoader.item && win.page === "app") {
            win.raise()
            win.requestActivate()
            shellLoader.item.openSettings(tab)
        }
    }

    // Resize handles around the frameless window.
    component Edge: MouseArea {
        property int edges: Qt.LeftEdge
        property int shape: Qt.SizeHorCursor
        z: 1000
        hoverEnabled: true
        visible: !win.maximized && !win.nativeFrame
        cursorShape: shape
        onPressed: win.startSystemResize(edges)
    }
    Edge { edges: Qt.LeftEdge; shape: Qt.SizeHorCursor; anchors.left: parent.left; anchors.top: parent.top; anchors.bottom: parent.bottom; anchors.topMargin: 8; anchors.bottomMargin: 8; width: 5 }
    Edge { edges: Qt.RightEdge; shape: Qt.SizeHorCursor; anchors.right: parent.right; anchors.top: parent.top; anchors.bottom: parent.bottom; anchors.topMargin: 8; anchors.bottomMargin: 8; width: 5 }
    Edge { edges: Qt.TopEdge; shape: Qt.SizeVerCursor; anchors.top: parent.top; anchors.left: parent.left; anchors.right: parent.right; anchors.leftMargin: 8; anchors.rightMargin: 8; height: 4 }
    Edge { edges: Qt.BottomEdge; shape: Qt.SizeVerCursor; anchors.bottom: parent.bottom; anchors.left: parent.left; anchors.right: parent.right; anchors.leftMargin: 8; anchors.rightMargin: 8; height: 5 }
    Edge { edges: Qt.LeftEdge | Qt.TopEdge; shape: Qt.SizeFDiagCursor; anchors.left: parent.left; anchors.top: parent.top; width: 8; height: 8 }
    Edge { edges: Qt.RightEdge | Qt.TopEdge; shape: Qt.SizeBDiagCursor; anchors.right: parent.right; anchors.top: parent.top; width: 8; height: 8 }
    Edge { edges: Qt.LeftEdge | Qt.BottomEdge; shape: Qt.SizeBDiagCursor; anchors.left: parent.left; anchors.bottom: parent.bottom; width: 8; height: 8 }
    Edge { edges: Qt.RightEdge | Qt.BottomEdge; shape: Qt.SizeFDiagCursor; anchors.right: parent.right; anchors.bottom: parent.bottom; width: 8; height: 8 }
}
