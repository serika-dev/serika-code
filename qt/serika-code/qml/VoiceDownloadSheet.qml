import QtQuick
import QtQuick.Layouts

// Asks before the voice model is downloaded: what it is, how big, and that speech never leaves
// this computer. Opens whenever `voice.askDownload` names a model (the mic, or Settings).
Sheet {
    id: sheet
    readonly property var dict: ipc.strings
    function tr(key, fallback, values) { return Format.tr(dict, key, fallback, values) }
    readonly property string modelId: voice.askDownload
    function find(id) {
        const list = voice.status.models || []
        for (let i = 0; i < list.length; ++i)
            if (list[i].id === id) return list[i]
        return null
    }
    readonly property var model: find(modelId)
    // The accurate model works with a small streaming one; that one alone is the lighter choice.
    readonly property var smaller: model && model.live ? find(model.live) : null

    title: tr("VoiceDownloadTitle", "Download voice control?")
    maxWidth: 560
    onClosed: if (voice.askDownload.length > 0) voice.confirmDownload(false)

    Connections {
        target: voice
        function onAskDownloadChanged() {
            if (voice.askDownload.length > 0) sheet.open()
            else if (sheet.opened) sheet.close()
        }
    }
    Component.onCompleted: if (voice.askDownload.length > 0) open()

    ColumnLayout {
        x: 24
        width: parent.width - 48
        spacing: 16

        Item { Layout.preferredHeight: 2 }

        RowLayout {
            Layout.fillWidth: true
            spacing: 14
            Rectangle {
                Layout.alignment: Qt.AlignTop
                implicitWidth: 40
                implicitHeight: 40
                radius: 12
                color: Qt.rgba(Theme.accent.r, Theme.accent.g, Theme.accent.b, 0.14)
                Icon { anchors.centerIn: parent; name: "mic"; size: 18; color: Theme.accentSecondary }
            }
            Text {
                Layout.fillWidth: true
                wrapMode: Text.WordWrap
                text: sheet.tr("VoiceDownloadBody",
                               "Serika understands speech with a model that runs on this computer. Your voice is never recorded or sent anywhere: the audio stays in memory and only the text is used.")
                color: Theme.textSecondary
                font.family: Theme.sans
                font.pixelSize: 14
                lineHeight: 1.25
            }
        }

        Rectangle {
            Layout.fillWidth: true
            implicitHeight: facts.implicitHeight + 28
            radius: 12
            color: Theme.hover
            ColumnLayout {
                id: facts
                anchors.fill: parent
                anchors.margins: 14
                spacing: 6
                Text {
                    Layout.fillWidth: true
                    text: sheet.model ? sheet.model.label + " · " + voice.formatSize(sheet.model.downloadSize || 0) : ""
                    color: Theme.text
                    font.family: Theme.sans
                    font.pixelSize: 14
                    font.weight: Font.DemiBold
                }
                Text {
                    Layout.fillWidth: true
                    wrapMode: Text.WordWrap
                    text: sheet.model ? sheet.model.description : ""
                    color: Theme.textSecondary
                    font.family: Theme.sans
                    font.pixelSize: 13
                }
                Text {
                    Layout.fillWidth: true
                    visible: sheet.smaller !== null
                    wrapMode: Text.WordWrap
                    text: sheet.tr("VoiceDownloadAccurate", "It is a large download, but it understands you much better than the small model, especially with an accent, casual speech or a noisy room.")
                    color: Theme.textSecondary
                    font.family: Theme.sans
                    font.pixelSize: 13
                }
                Text {
                    Layout.fillWidth: true
                    wrapMode: Text.WordWrap
                    text: sheet.tr("VoiceDownloadWhere", "From the sherpa-onnx project (GitHub and Hugging Face), checked against fixed checksums. You can delete it in Settings › Voice.")
                    color: Theme.textDim
                    font.family: Theme.sans
                    font.pixelSize: 12
                }
            }
        }

        RowLayout {
            Layout.fillWidth: true
            spacing: 10
            GhostButton {
                visible: sheet.smaller !== null && !sheet.smaller.installed
                text: sheet.smaller ? sheet.tr("VoiceDownloadSmaller", "Small model only ({size})", { size: voice.formatSize(sheet.smaller.downloadSize || 0) }) : ""
                implicitHeight: 40
                onClicked: voice.confirmDownload(true, sheet.smaller.id)
            }
            Item { Layout.fillWidth: true }
            GhostButton {
                text: sheet.tr("PilotNotNow", "Not now")
                implicitHeight: 40
                onClicked: voice.confirmDownload(false)
            }
            AccentButton {
                text: sheet.model ? sheet.tr("VoiceDownloadButton", "Download {size}", { size: voice.formatSize(sheet.model.downloadSize || 0) }) : sheet.tr("Download", "Download")
                implicitHeight: 40
                implicitWidth: 170
                onClicked: voice.confirmDownload(true)
            }
        }

        Item { Layout.preferredHeight: 8 }
    }
}
