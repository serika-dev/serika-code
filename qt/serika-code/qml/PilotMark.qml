import QtQuick

// Serika Pilot's mark: a violet-to-pink orb with a pointer, a light orbiting it while Pilot works.
Item {
    id: mark
    property real size: 28
    property bool busy: false
    property bool paused: false
    width: size
    height: size

    Rectangle {
        anchors.fill: parent
        radius: width / 2
        gradient: Gradient {
            orientation: Gradient.Vertical
            GradientStop { position: 0; color: mark.paused ? "#fbbf24" : Qt.lighter(Theme.accent, 1.15) }
            GradientStop { position: 1; color: mark.paused ? "#d97706" : "#db2777" }
        }
    }
    // A pointer arrow, drawn so it needs no icon file.
    Canvas {
        anchors.centerIn: parent
        width: mark.size * 0.5
        height: mark.size * 0.5
        onPaint: {
            const ctx = getContext("2d")
            ctx.reset()
            ctx.fillStyle = "white"
            ctx.beginPath()
            ctx.moveTo(width * 0.18, height * 0.05)
            ctx.lineTo(width * 0.86, height * 0.55)
            ctx.lineTo(width * 0.52, height * 0.6)
            ctx.lineTo(width * 0.68, height * 0.95)
            ctx.lineTo(width * 0.52, height * 1.0)
            ctx.lineTo(width * 0.37, height * 0.66)
            ctx.lineTo(width * 0.15, height * 0.86)
            ctx.closePath()
            ctx.fill()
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
            width: mark.size * 0.22
            height: width
            radius: width / 2
            color: "white"
            opacity: 0.9
            x: parent.width / 2 - width / 2
            y: -width * 0.25
        }
    }
}
