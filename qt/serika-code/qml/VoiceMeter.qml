import QtQuick

// A small live level meter for the microphone: five bars that rise with your voice.
Row {
    id: meter
    property real level: 0
    property bool active: true
    property color color: Theme.accent
    property real barHeight: 16
    spacing: 2

    Repeater {
        model: 5
        delegate: Rectangle {
            required property int index
            // The middle bars move most, like a voice.
            readonly property real weight: [0.55, 0.8, 1.0, 0.8, 0.55][index]
            anchors.verticalCenter: parent.verticalCenter
            width: 3
            radius: 1.5
            height: Math.max(3, meter.barHeight * Math.min(1, (meter.active ? meter.level : 0) * weight * 1.25 + 0.12))
            color: meter.color
            opacity: meter.active ? 0.95 : 0.45
            Behavior on height { NumberAnimation { duration: 90; easing.type: Easing.OutQuad } }
        }
    }
}
