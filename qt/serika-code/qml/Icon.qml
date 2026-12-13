import QtQuick
import QtQuick.Effects

// Feather icon (the set SerikaChat uses), recolored from the theme.
Item {
    id: root
    property string name: "search"
    property real size: 16
    property color color: Theme.textDim
    implicitWidth: size
    implicitHeight: size
    width: size
    height: size

    // The software renderer (--software) cannot run MultiEffect. There the SVG is recolored
    // before it is drawn, by the "icon" image provider in main.cpp.
    readonly property bool soft: GraphicsInfo.api === GraphicsInfo.Software
    Image {
        anchors.fill: parent
        visible: root.soft
        source: root.soft && root.name.length > 0
                ? "image://icon/" + root.name + "/" + Math.round(root.color.r * 255) + "," + Math.round(root.color.g * 255) + "," + Math.round(root.color.b * 255)
                : ""
        opacity: root.color.a
        sourceSize: Qt.size(Math.ceil(root.size * 2), Math.ceil(root.size * 2))
        smooth: true
    }
    Image {
        id: glyph
        anchors.fill: parent
        source: root.name.length > 0 ? Qt.resolvedUrl("icons/" + root.name + ".svg") : ""
        sourceSize: Qt.size(Math.ceil(root.size * 2), Math.ceil(root.size * 2))
        smooth: true
        mipmap: true
        visible: false
    }
    MultiEffect {
        anchors.fill: parent
        visible: !root.soft
        source: glyph
        colorization: 1.0
        colorizationColor: root.color
    }
}
