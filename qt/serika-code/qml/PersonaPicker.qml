import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

// The character the agent plays in this chat: a pill with its avatar and name, and a searchable
// list of your serika.dev characters, your favourites and public ones. "None" is Serika herself.
Rectangle {
    id: picker
    property bool iconOnly: false
    readonly property var dict: ipc.strings
    readonly property var current: personas.current
    readonly property bool chosen: (current.name || "").length > 0
    readonly property string label: chosen ? current.name : Format.tr(dict, "PersonaNone", "Serika")
    function open() { if (!menu.opened) menu.open() }

    implicitHeight: 30
    implicitWidth: row.implicitWidth + (iconOnly ? 16 : 22)
    radius: height / 2
    color: chosen ? Theme.accentSoft : (area.containsMouse || menu.opened ? Theme.hover : "transparent")
    border.width: 1
    border.color: chosen ? Theme.accent : Theme.border
    Behavior on color { ColorAnimation { duration: Theme.motionFast } }

    Row {
        id: row
        anchors.centerIn: parent
        spacing: 6
        Avatar {
            visible: picker.chosen
            anchors.verticalCenter: parent.verticalCenter
            size: 18
            source: picker.current.avatar || ""
            name: picker.label
        }
        Icon {
            visible: !picker.chosen
            anchors.verticalCenter: parent.verticalCenter
            name: "user"
            size: 14
            color: Theme.textSecondary
        }
        Text {
            visible: !picker.iconOnly
            anchors.verticalCenter: parent.verticalCenter
            width: Math.min(implicitWidth, 120)
            text: picker.label
            elide: Text.ElideRight
            color: picker.chosen ? Theme.accentSecondary : Theme.textSecondary
            font.family: Theme.sans
            font.pixelSize: 13
        }
    }
    MouseArea {
        id: area
        anchors.fill: parent
        hoverEnabled: true
        cursorShape: Qt.PointingHandCursor
        onClicked: menu.opened ? menu.close() : menu.open()
    }
    ToolTip.visible: area.containsMouse && !menu.opened
    ToolTip.delay: 500
    ToolTip.text: Format.tr(dict, "PersonaHelp", "Character: give the agent a serika.dev character to play in this chat")

    Popover {
        id: menu
        y: -height - 8
        width: 340
        onOpened: { search.text = ""; personas.search(""); search.focusInput() }
        contentItem: ColumnLayout {
            spacing: 4
            Text {
                Layout.leftMargin: 10
                Layout.topMargin: 6
                text: Format.tr(picker.dict, "PersonaTitle", "Character")
                color: Theme.textDim
                font.family: Theme.sans
                font.pixelSize: 12
            }
            Text {
                Layout.fillWidth: true
                Layout.leftMargin: 10
                Layout.rightMargin: 10
                text: Format.tr(picker.dict, "PersonaIntro", "The agent talks like this serika.dev character. It works and follows your permissions exactly as before.")
                wrapMode: Text.WordWrap
                color: Theme.textDim
                font.family: Theme.sans
                font.pixelSize: 12
            }
            Field {
                id: search
                Layout.fillWidth: true
                Layout.margins: 6
                implicitHeight: 38
                icon: "search"
                placeholder: Format.tr(picker.dict, "PersonaSearch", "Search characters")
                onTextChanged: searchTimer.restart()
            }
            Timer { id: searchTimer; interval: 300; onTriggered: personas.search(search.text) }

            ListView {
                id: list
                Layout.fillWidth: true
                Layout.preferredHeight: Math.min(contentHeight, 320)
                clip: true
                boundsBehavior: Flickable.StopAtBounds
                model: [{ id: "", name: Format.tr(picker.dict, "PersonaNoneRow", "None (Serika)"),
                          description: Format.tr(picker.dict, "PersonaNoneHelp", "Serika's own voice") }].concat(personas.results)
                ScrollBar.vertical: ScrollBar { policy: list.contentHeight > list.height ? ScrollBar.AsNeeded : ScrollBar.AlwaysOff }
                delegate: Rectangle {
                    id: rowItem
                    required property var modelData
                    readonly property bool none: modelData.id === ""
                    readonly property bool current: none ? !picker.chosen : modelData.id === picker.current.id
                    width: list.width
                    height: 48
                    radius: 8
                    color: current ? Theme.active : (rowArea.containsMouse ? Theme.hover : "transparent")
                    RowLayout {
                        anchors.fill: parent
                        anchors.leftMargin: 8
                        anchors.rightMargin: 10
                        spacing: 10
                        Item {
                            Layout.preferredWidth: 32
                            Layout.preferredHeight: 32
                            Avatar {
                                visible: !rowItem.none
                                anchors.fill: parent
                                size: 32
                                source: rowItem.modelData.avatar || ""
                                name: rowItem.modelData.name || ""
                            }
                            Image {
                                visible: rowItem.none
                                anchors.fill: parent
                                source: Qt.resolvedUrl("app/serika-code-64.png")
                                sourceSize: Qt.size(64, 64)
                                smooth: true
                            }
                        }
                        ColumnLayout {
                            Layout.fillWidth: true
                            spacing: 1
                            RowLayout {
                                spacing: 6
                                Text {
                                    Layout.maximumWidth: 190
                                    text: rowItem.modelData.name || ""
                                    elide: Text.ElideRight
                                    color: Theme.text
                                    font.family: Theme.sans
                                    font.pixelSize: 14
                                }
                                Tag {
                                    visible: !!rowItem.modelData.own
                                    text: Format.tr(picker.dict, "PersonaYours", "Yours")
                                }
                                Tag {
                                    visible: !!rowItem.modelData.favorite
                                    accent: true
                                    text: Format.tr(picker.dict, "PersonaFavourite", "Favourite")
                                }
                            }
                            Text {
                                Layout.fillWidth: true
                                visible: text.length > 0
                                text: rowItem.modelData.description || ""
                                elide: Text.ElideRight
                                color: Theme.textDim
                                font.family: Theme.sans
                                font.pixelSize: 12
                            }
                        }
                        BusyIndicator {
                            visible: personas.choosing === rowItem.modelData.id && !rowItem.none
                            running: visible
                            Layout.preferredWidth: 18
                            Layout.preferredHeight: 18
                        }
                        Icon { visible: rowItem.current; name: "check"; size: 16; color: Theme.text }
                    }
                    MouseArea {
                        id: rowArea
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onClicked: {
                            if (rowItem.none) {
                                personas.clear()
                                menu.close()
                            } else {
                                personas.choose(rowItem.modelData.id)
                            }
                        }
                    }
                }
            }
            Connections {
                target: personas
                function onCurrentChanged() { if (personas.choosing.length === 0) menu.close() }
            }
            Text {
                Layout.fillWidth: true
                Layout.margins: 10
                visible: personas.loading || personas.error.length > 0 || (!personas.loading && personas.results.length === 0 && search.text.length > 0)
                text: personas.error.length > 0 ? personas.error
                      : personas.loading ? Format.tr(picker.dict, "PersonaLoading", "Looking on serika.dev…")
                      : Format.tr(picker.dict, "PersonaNothing", "No characters found")
                wrapMode: Text.WordWrap
                color: personas.error.length > 0 ? Theme.warning : Theme.textDim
                font.family: Theme.sans
                font.pixelSize: 12
            }
            Text {
                Layout.fillWidth: true
                Layout.leftMargin: 10
                Layout.rightMargin: 10
                Layout.bottomMargin: 6
                visible: picker.chosen && (picker.current.voiceName || "").length > 0
                text: Format.tr(picker.dict, "PersonaVoice", "Spoken replies use {name}'s voice ({voice}).", { name: picker.current.name || "", voice: picker.current.voiceName || "" })
                wrapMode: Text.WordWrap
                color: Theme.textDim
                font.family: Theme.sans
                font.pixelSize: 12
            }
        }
    }
}
