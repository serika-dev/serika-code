import QtQuick
import QtQuick.Layouts

// Shown the first time you turn on Serika Pilot: it looks at the screen after nearly every step,
// and each look is an image the model reads, so it uses your allowance much faster than a chat.
Sheet {
    id: sheet
    readonly property var dict: ipc.strings
    function tr(key, fallback, values) { return Format.tr(dict, key, fallback, values) }

    title: tr("PilotUsageTitle", "Serika Pilot uses a lot more usage")
    maxWidth: 520

    ColumnLayout {
        x: 24
        width: parent.width - 48
        spacing: 16

        Item { Layout.preferredHeight: 2 }

        RowLayout {
            Layout.fillWidth: true
            spacing: 14
            // A small amber badge: this costs more than usual.
            Rectangle {
                Layout.alignment: Qt.AlignTop
                implicitWidth: 40
                implicitHeight: 40
                radius: 12
                color: Qt.rgba(Theme.warning.r, Theme.warning.g, Theme.warning.b, 0.14)
                Icon { anchors.centerIn: parent; name: "zap"; size: 18; color: Theme.warning }
            }
        Text {
            Layout.fillWidth: true
            wrapMode: Text.WordWrap
            text: sheet.tr("PilotUsageBody",
                           "To control your computer, Serika takes a screenshot after almost every click or keystroke and sends it to the model. Each screenshot costs as much as a long message, so a task can use 10 to 50 times more of your allowance (or your Claude Code / Codex limits) than the same request in a normal chat.")
            color: Theme.textSecondary
            font.family: Theme.sans
            font.pixelSize: 14
            lineHeight: 1.25
        }
        }

        Rectangle {
            Layout.fillWidth: true
            implicitHeight: tips.implicitHeight + 28
            radius: 12
            color: Theme.hover
            ColumnLayout {
                id: tips
                anchors.fill: parent
                anchors.margins: 14
                spacing: 8
                Repeater {
                    model: [
                        sheet.tr("PilotUsageTip1", "Give one clear goal per task; vague requests take more steps."),
                        sheet.tr("PilotUsageTip2", "A fast model keeps each step cheap; switch models from the picker."),
                        sheet.tr("PilotUsageTip3", "Stop anytime with Esc Esc. You can see your usage in the sidebar.")
                    ]
                    delegate: RowLayout {
                        required property string modelData
                        Layout.fillWidth: true
                        spacing: 8
                        Icon { name: "check"; size: 13; color: Theme.accentSecondary; Layout.alignment: Qt.AlignTop; Layout.topMargin: 2 }
                        Text {
                            Layout.fillWidth: true
                            wrapMode: Text.WordWrap
                            text: modelData
                            color: Theme.text
                            font.family: Theme.sans
                            font.pixelSize: 13
                        }
                    }
                }
            }
        }

        // "Don't show this again", in the app's own style
        Row {
            id: dontAsk
            property bool checked: false
            spacing: 8
            Rectangle {
                anchors.verticalCenter: parent.verticalCenter
                width: 18
                height: 18
                radius: 5
                color: dontAsk.checked ? Theme.accent : "transparent"
                border.width: dontAsk.checked ? 0 : 1.5
                border.color: Theme.border
                Behavior on color { ColorAnimation { duration: Theme.motionFast } }
                Icon { anchors.centerIn: parent; visible: dontAsk.checked; name: "check"; size: 12; color: "white" }
            }
            Text {
                anchors.verticalCenter: parent.verticalCenter
                text: sheet.tr("DontShowAgain", "Don't show this again")
                color: Theme.textSecondary
                font.family: Theme.sans
                font.pixelSize: 13
            }
            TapHandler { onTapped: dontAsk.checked = !dontAsk.checked }
            HoverHandler { cursorShape: Qt.PointingHandCursor }
        }

        RowLayout {
            Layout.fillWidth: true
            spacing: 10
            Item { Layout.fillWidth: true }
            GhostButton {
                text: sheet.tr("Cancel", "Cancel")
                implicitHeight: 40
                onClicked: sheet.close()
            }
            AccentButton {
                text: sheet.tr("PilotTurnOn", "Turn on Pilot")
                implicitHeight: 40
                implicitWidth: 140
                onClicked: { ipc.confirmPilotMode(dontAsk.checked); sheet.close() }
            }
        }

        // Breathing room under the buttons, matching the space above the text.
        Item { Layout.preferredHeight: 8 }
    }
}
