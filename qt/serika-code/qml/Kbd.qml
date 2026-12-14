import QtQuick

Rectangle {
    id: kbd
    property string label: ""
    // Qt maps Ctrl to ⌘ on macOS, so the hints show the Mac symbols there: "Ctrl Shift G" → "⌘⇧G".
    readonly property string shown: Qt.platform.os !== "osx" ? label
        : label.replace(/\bCtrl\b/g, "⌘").replace(/\bShift\b/g, "⇧").replace(/\bAlt\b/g, "⌥")
               .replace(/([⌘⇧⌥])[ +]+/g, "$1")
    implicitWidth: Math.max(20, text.implicitWidth + 10)
    implicitHeight: 18
    radius: 4
    color: "transparent"
    border.width: 1
    border.color: Theme.border

    Text {
        id: text
        anchors.centerIn: parent
        text: kbd.shown
        color: Theme.textDim
        font.family: Theme.sans
        font.pixelSize: 10
        font.weight: Font.Medium
    }
}
