import QtQuick

// Serika Pilot's overlay: a transparent, always-on-top window over the display Pilot controls.
// Clicks go straight through it. It shows a soft glowing edge while Pilot is active, a ring
// where Pilot is about to click, the annotations the model draws (overlay_show, see PilotInk),
// and captions (a walkthrough's change as its steps appear).
// It is kept out of screen captures (pilot.prepareWindow), or hidden for each capture where the
// system cannot do that, so the model never sees it.
Window {
    id: overlay
    readonly property rect area: pilot.screenRect
    x: area.x
    y: area.y
    width: Math.max(1, area.width)
    height: Math.max(1, area.height)
    color: "transparent"
    flags: Qt.FramelessWindowHint | Qt.WindowStaysOnTopHint | Qt.WindowTransparentForInput
           | Qt.WindowDoesNotAcceptFocus | Qt.Tool | Qt.NoDropShadowWindowHint
    transientParent: null
    title: "Serika Pilot overlay"

    readonly property bool working: pilot.active && !pilot.paused
    readonly property bool wanted: pilot.overlaySupported
                                   && (pilot.active || pilot.paused || overlay.ink.length > 0 || overlay.captionList.length > 0)
    visible: wanted
    onVisibleChanged: if (visible) pilot.prepareWindow(overlay, true)

    // ---- The drawing clock ------------------------------------------------------------------
    // Annotations draw themselves from `now` and each item's start time (t0, epoch ms). The
    // clock only ticks while something is still drawing; the screenshot harness sets it.
    readonly property bool frozen: pilot.shotPrefix.length > 0
    property double now: Date.now()
    property double busyUntil: 0
    // What is drawn: kept through the fade-out after the backend clears it.
    property var ink: []
    property var captionList: []
    property real inkOpacity: 1
    readonly property var latest: latestOf(ink, now)
    readonly property string currentCaption: {
        let text = "", at = -Infinity
        for (const c of captionList)
            if (c.t0 <= now && c.t0 >= at) { at = c.t0; text = c.text }
        return text
    }

    // The caption keeps its text while it fades out.
    property string shownCaption: ""
    onCurrentCaptionChanged: if (currentCaption.length > 0) shownCaption = currentCaption

    function frozenNow() { return pilot.demoBase + (pilot.shotTime >= 0 ? pilot.shotTime : 600000) }
    function latestOf(list, t) {
        let spot = -1, pointer = -1, spotAt = -Infinity, pointerAt = -Infinity
        for (const item of list) {
            if (item.t0 > t) continue
            if (item.type === "spotlight" && item.t0 >= spotAt) { spotAt = item.t0; spot = item.serial }
            if (item.type === "pointer" && item.t0 >= pointerAt) { pointerAt = item.t0; pointer = item.serial }
        }
        return { spot: spot, pointer: pointer }
    }
    function syncInk() {
        const items = pilot.items, captions = pilot.captions
        if (items.length === 0 && captions.length === 0) {
            if ((ink.length > 0 || captionList.length > 0) && !fadeOut.running) fadeOut.start()
            return
        }
        fadeOut.stop()
        inkOpacity = 1
        ink = items
        captionList = captions
        now = frozen ? frozenNow() : Date.now()
        let until = 0
        for (const item of items)
            until = Math.max(until, item.t0 + (item.type === "pointer" ? (item.moveMs || 0) + 2800 : 1900))
        for (const c of captions)
            until = Math.max(until, c.t0 + 50)
        busyUntil = until
    }
    Connections {
        target: pilot
        function onOverlayChanged() { overlay.syncInk() }
    }
    Component.onCompleted: syncInk()
    FrameAnimation {
        running: overlay.visible && !overlay.frozen && overlay.now < overlay.busyUntil
        onTriggered: overlay.now = Date.now()
    }
    SequentialAnimation {
        id: fadeOut
        NumberAnimation { target: overlay; property: "inkOpacity"; to: 0; duration: 380; easing.type: Easing.InCubic }
        ScriptAction { script: { overlay.ink = []; overlay.captionList = []; overlay.inkOpacity = 1 } }
    }

    readonly property color accent: Theme.accent
    readonly property color accent2: "#ec4899"
    readonly property color edge: pilot.paused ? "#f59e0b" : accent

    Item {
        id: stage
        anchors.fill: parent
        // Hidden at once (no fade) while a capture runs on systems that cannot exclude it.
        visible: !pilot.captureHidden

        // ---- Glowing edge -------------------------------------------------------------------
        Item {
            id: glow
            anchors.fill: parent
            opacity: pilot.active || pilot.paused ? 1 : 0
            Behavior on opacity { NumberAnimation { duration: 420; easing.type: Easing.OutCubic } }
            property real pulse: 1
            SequentialAnimation on pulse {
                running: overlay.working && overlay.visible
                loops: Animation.Infinite
                NumberAnimation { to: 0.55; duration: 1300; easing.type: Easing.InOutSine }
                NumberAnimation { to: 1.0; duration: 1300; easing.type: Easing.InOutSine }
            }
            readonly property real depth: 34
            readonly property color c: Qt.rgba(overlay.edge.r, overlay.edge.g, overlay.edge.b, 0.5 * pulse)
            readonly property color c2: Qt.rgba(overlay.accent2.r, overlay.accent2.g, overlay.accent2.b, pilot.paused ? 0 : 0.32 * pulse)

            Rectangle {
                anchors { top: parent.top; left: parent.left; right: parent.right }
                height: glow.depth
                gradient: Gradient {
                    GradientStop { position: 0; color: glow.c }
                    GradientStop { position: 1; color: "transparent" }
                }
            }
            Rectangle {
                anchors { bottom: parent.bottom; left: parent.left; right: parent.right }
                height: glow.depth
                gradient: Gradient {
                    GradientStop { position: 0; color: "transparent" }
                    GradientStop { position: 1; color: glow.c2.a > 0 ? glow.c2 : glow.c }
                }
            }
            Rectangle {
                anchors { top: parent.top; bottom: parent.bottom; left: parent.left }
                width: glow.depth
                gradient: Gradient {
                    orientation: Gradient.Horizontal
                    GradientStop { position: 0; color: glow.c }
                    GradientStop { position: 1; color: "transparent" }
                }
            }
            Rectangle {
                anchors { top: parent.top; bottom: parent.bottom; right: parent.right }
                width: glow.depth
                gradient: Gradient {
                    orientation: Gradient.Horizontal
                    GradientStop { position: 0; color: "transparent" }
                    GradientStop { position: 1; color: glow.c2.a > 0 ? glow.c2 : glow.c }
                }
            }
            // A crisp line right at the edge.
            Rectangle {
                anchors.fill: parent
                color: "transparent"
                border.width: 3
                border.color: Qt.rgba(overlay.edge.r, overlay.edge.g, overlay.edge.b, 0.55 + 0.4 * glow.pulse)
            }
        }

        // ---- Annotations (overlay_show): PilotInk draws each one -----------------------------
        Item {
            id: inkLayer
            anchors.fill: parent
            opacity: overlay.inkOpacity
            Repeater {
                model: overlay.ink
                delegate: PilotInk {
                    stageW: overlay.width
                    stageH: overlay.height
                    now: overlay.now
                    activeSpot: overlay.latest.spot
                    activePointer: overlay.latest.pointer
                }
            }
        }

        // ---- Where Pilot is about to act ----------------------------------------------------
        Item {
            id: ring
            readonly property var t: pilot.target
            x: (t.x || 0) * overlay.width
            y: (t.y || 0) * overlay.height
            opacity: 0
            Rectangle {
                id: halo
                anchors.centerIn: parent
                width: 58
                height: 58
                radius: 29
                color: "transparent"
                border.width: 3
                border.color: overlay.accent
            }
            Rectangle {
                id: ripple
                anchors.centerIn: parent
                width: 58
                height: 58
                radius: 29
                color: Qt.rgba(overlay.accent.r, overlay.accent.g, overlay.accent.b, 0.35)
                opacity: 0
            }
            Rectangle {
                anchors.centerIn: parent
                width: 14
                height: 14
                radius: 7
                color: overlay.accent
                border.width: 2
                border.color: "white"
            }
            PilotChip {
                text: ring.t.label || ""
                visible: text.length > 0
                tint: Qt.lighter(overlay.accent, 1.2)
                x: 36
                y: -height / 2
            }
            SequentialAnimation {
                id: play
                ParallelAnimation {
                    NumberAnimation { target: ring; property: "opacity"; from: 0; to: 1; duration: 140 }
                    NumberAnimation { target: halo; property: "scale"; from: 2.4; to: 1; duration: 420; easing.type: Easing.OutCubic }
                }
                ParallelAnimation {
                    NumberAnimation { target: ripple; property: "scale"; from: 0.6; to: 2.0; duration: 620; easing.type: Easing.OutCubic }
                    NumberAnimation { target: ripple; property: "opacity"; from: 0.8; to: 0; duration: 620 }
                }
                PauseAnimation { duration: 900 }
                NumberAnimation { target: ring; property: "opacity"; to: 0; duration: 500 }
            }
            Connections {
                target: pilot
                function onTargetChanged() {
                    if (pilot.target.serial !== undefined) play.restart()
                    else ring.opacity = 0
                }
            }
            Component.onCompleted: if (pilot.demo && pilot.target.serial !== undefined) { ring.opacity = 1; halo.scale = 1 }
        }

        // ---- Caption: Pilot's short reply on the screen -------------------------------------
        Rectangle {
            id: captionBox
            visible: opacity > 0
            opacity: overlay.currentCaption.length > 0 ? overlay.inkOpacity : 0
            Behavior on opacity { enabled: !overlay.frozen; NumberAnimation { duration: 240; easing.type: Easing.OutCubic } }
            anchors.horizontalCenter: parent.horizontalCenter
            anchors.bottom: parent.bottom
            anchors.bottomMargin: 72
            width: Math.min(captionText.implicitWidth + 76, overlay.width * 0.62)
            height: captionText.implicitHeight + 30
            radius: 18
            color: "#f0141418"
            border.width: 1
            border.color: Qt.rgba(overlay.accent.r, overlay.accent.g, overlay.accent.b, 0.55)
            PilotMark {
                id: captionMark
                anchors.left: parent.left
                anchors.leftMargin: 16
                anchors.verticalCenter: parent.verticalCenter
                size: 22
                busy: false
            }
            Text {
                id: captionText
                anchors.left: captionMark.right
                anchors.leftMargin: 12
                anchors.right: parent.right
                anchors.rightMargin: 22
                anchors.verticalCenter: parent.verticalCenter
                text: overlay.shownCaption
                wrapMode: Text.WordWrap
                color: "white"
                font.family: Theme.sans
                font.pixelSize: 18
                lineHeight: 1.15
            }
        }
    }
}
