import QtQuick

// A small label next to something Serika Pilot points at (a ring, a box, an arrow, a step).
Rectangle {
    property alias text: chipText.text
    property color tint: "#8b5cf6"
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
