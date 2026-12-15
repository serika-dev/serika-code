import QtQuick

// Serika Pilot's overlay: a transparent, always-on-top window over the display Pilot controls.
// Clicks go straight through it. It shows a soft glowing edge while Pilot is active, a ring
// where Pilot is about to click, the annotations the model draws (overlay_show), and captions.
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
                                   && (pilot.active || pilot.paused || pilot.items.length > 0 || pilot.caption.length > 0)
    visible: wanted
    onVisibleChanged: if (visible) pilot.prepareWindow(overlay, true)

    readonly property color accent: Theme.accent
    readonly property color accent2: "#ec4899"
    readonly property color edge: pilot.paused ? "#f59e0b" : accent

    function tone(name) {
        if (name === "red") return "#f43f5e"
        if (name === "green") return "#22c55e"
        if (name === "yellow") return "#facc15"
        if (name === "blue") return "#3b82f6"
        if (name === "white") return "#ffffff"
        return Qt.lighter(overlay.accent, 1.15)
    }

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

        // ---- Annotations (overlay_show) -----------------------------------------------------
        Repeater {
            model: pilot.items
            delegate: Item {
                id: mark
                required property var modelData
                readonly property string kind: modelData.type || ""
                readonly property color tint: overlay.tone(modelData.color)
                anchors.fill: parent
                opacity: 0
                Component.onCompleted: opacity = 1
                Behavior on opacity { NumberAnimation { duration: 260; easing.type: Easing.OutCubic } }

                // Circle: a ring with a soft fill that breathes.
                Rectangle {
                    id: circle
                    visible: mark.kind === "circle"
                    readonly property real r: Math.max(10, (mark.modelData.r || 0.02) * overlay.width)
                    x: (mark.modelData.x || 0) * overlay.width - r
                    y: (mark.modelData.y || 0) * overlay.height - r
                    width: r * 2
                    height: r * 2
                    radius: r
                    color: Qt.rgba(mark.tint.r, mark.tint.g, mark.tint.b, 0.14)
                    border.width: 4
                    border.color: mark.tint
                    SequentialAnimation on scale {
                        running: circle.visible && overlay.visible
                        loops: Animation.Infinite
                        NumberAnimation { to: 1.1; duration: 700; easing.type: Easing.InOutSine }
                        NumberAnimation { to: 1.0; duration: 700; easing.type: Easing.InOutSine }
                    }
                }
                Chip {
                    visible: mark.kind === "circle" && text.length > 0
                    text: mark.modelData.label || ""
                    tint: mark.tint
                    x: circle.x + circle.width / 2 - width / 2
                    y: circle.y + circle.height + 10
                }

                // Box.
                Rectangle {
                    id: box
                    visible: mark.kind === "box"
                    x: (mark.modelData.x || 0) * overlay.width
                    y: (mark.modelData.y || 0) * overlay.height
                    width: (mark.modelData.w || 0) * overlay.width
                    height: (mark.modelData.h || 0) * overlay.height
                    radius: 8
                    color: Qt.rgba(mark.tint.r, mark.tint.g, mark.tint.b, 0.08)
                    border.width: 3
                    border.color: mark.tint
                }
                Chip {
                    visible: mark.kind === "box" && text.length > 0
                    text: mark.modelData.label || ""
                    tint: mark.tint
                    x: box.x
                    y: box.y - height - 8
                }

                // Arrow: a shaft and a head, pointing from (x1, y1) to (x2, y2).
                Item {
                    id: arrow
                    visible: mark.kind === "arrow"
                    readonly property real ax: (mark.modelData.x1 || 0) * overlay.width
                    readonly property real ay: (mark.modelData.y1 || 0) * overlay.height
                    readonly property real bx: (mark.modelData.x2 || 0) * overlay.width
                    readonly property real by: (mark.modelData.y2 || 0) * overlay.height
                    readonly property real length: Math.sqrt((bx - ax) * (bx - ax) + (by - ay) * (by - ay))
                    x: ax
                    y: ay - 14
                    width: Math.max(1, length)
                    height: 28
                    transformOrigin: Item.Left
                    rotation: Math.atan2(by - ay, bx - ax) * 180 / Math.PI
                    Rectangle {
                        anchors.verticalCenter: parent.verticalCenter
                        x: 0
                        width: Math.max(0, arrow.length - 18)
                        height: 5
                        radius: 2.5
                        color: mark.tint
                    }
                    Canvas {
                        anchors.right: parent.right
                        anchors.verticalCenter: parent.verticalCenter
                        width: 26
                        height: 26
                        property color fill: mark.tint
                        onFillChanged: requestPaint()
                        onPaint: {
                            const ctx = getContext("2d")
                            ctx.reset()
                            ctx.fillStyle = fill
                            ctx.beginPath()
                            ctx.moveTo(width, height / 2)
                            ctx.lineTo(0, 0)
                            ctx.lineTo(6, height / 2)
                            ctx.lineTo(0, height)
                            ctx.closePath()
                            ctx.fill()
                        }
                    }
                }
                Chip {
                    visible: mark.kind === "arrow" && text.length > 0
                    text: mark.modelData.label || ""
                    tint: mark.tint
                    x: arrow.ax - width / 2
                    y: arrow.ay + 12
                }

                // Text note.
                Rectangle {
                    visible: mark.kind === "text"
                    x: (mark.modelData.x || 0) * overlay.width
                    y: (mark.modelData.y || 0) * overlay.height
                    width: Math.min(note.implicitWidth + 28, overlay.width * 0.4)
                    height: note.implicitHeight + 18
                    radius: 12
                    color: "#ee141418"
                    border.width: 1
                    border.color: Qt.rgba(mark.tint.r, mark.tint.g, mark.tint.b, 0.6)
                    Text {
                        id: note
                        anchors.fill: parent
                        anchors.margins: 9
                        anchors.leftMargin: 14
                        anchors.rightMargin: 14
                        text: mark.modelData.text || ""
                        wrapMode: Text.WordWrap
                        color: mark.tint
                        font.family: Theme.sans
                        font.pixelSize: 17
                        font.weight: Font.DemiBold
                    }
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
            Chip {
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
            visible: pilot.caption.length > 0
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
                text: pilot.caption
                wrapMode: Text.WordWrap
                color: "white"
                font.family: Theme.sans
                font.pixelSize: 18
                lineHeight: 1.15
            }
        }
    }

    // A small label next to a ring, box or arrow.
    component Chip: Rectangle {
        property alias text: chipText.text
        property color tint: overlay.accent
        width: chipText.implicitWidth + 20
        height: chipText.implicitHeight + 10
        radius: height / 2
        color: "#f0141418"
        border.width: 1
        border.color: Qt.rgba(tint.r, tint.g, tint.b, 0.7)
        Text {
            id: chipText
            anchors.centerIn: parent
            color: "white"
            font.family: Theme.sans
            font.pixelSize: 14
            font.weight: Font.DemiBold
        }
    }
}
