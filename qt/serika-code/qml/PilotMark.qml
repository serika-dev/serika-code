import QtQuick

// Serika Pilot's mark: a disc in Serika purple with a white cursor. A small light orbits it
// while Pilot works; paused, the cursor gives way to two pause bars. Always the brand purple,
// whatever accent colour the theme uses, so Pilot looks the same everywhere it appears.
Item {
    id: mark
    property real size: 28
    property bool busy: false
    property bool paused: false
    readonly property color brand: "#8b5cf6"
    width: size
    height: size

    Rectangle {
        anchors.fill: parent
        radius: width / 2
        gradient: Gradient {
            orientation: Gradient.Vertical
            GradientStop { position: 0; color: Qt.lighter(mark.brand, 1.14) }
            GradientStop { position: 1; color: Qt.darker(mark.brand, 1.22) }
        }
        // A thin light rim so the disc reads on dark and light backgrounds alike.
        border.width: Math.max(1, mark.size / 28)
        border.color: Qt.rgba(1, 1, 1, 0.16)
    }

    Image {
        anchors.centerIn: parent
        // The arrow's visual weight sits up and left; nudge it so it looks centred.
        anchors.horizontalCenterOffset: mark.size * 0.03
        anchors.verticalCenterOffset: mark.size * 0.03
        width: Math.round(mark.size * 0.5)
        height: width
        sourceSize: Qt.size(width * 2, height * 2)
        source: "icons/pilot-cursor.svg"
        smooth: true
        opacity: mark.paused ? 0 : 1
        Behavior on opacity { NumberAnimation { duration: 150 } }
    }
    Row {
        anchors.centerIn: parent
        spacing: mark.size * 0.1
        opacity: mark.paused ? 1 : 0
        Behavior on opacity { NumberAnimation { duration: 150 } }
        Repeater {
            model: 2
            Rectangle {
                width: mark.size * 0.11
                height: mark.size * 0.36
                radius: width / 2
                color: "white"
            }
        }
    }

    Item {
        anchors.fill: parent
        visible: mark.busy
        RotationAnimation on rotation {
            running: mark.busy && mark.visible
            loops: Animation.Infinite
            from: 0
            to: 360
            duration: 1600
        }
        Rectangle {
            width: mark.size * 0.2
            height: width
            radius: width / 2
            color: "white"
            border.width: 1
            border.color: Qt.darker(mark.brand, 1.2)
            x: parent.width / 2 - width / 2
            y: -width * 0.3
        }
    }
}
