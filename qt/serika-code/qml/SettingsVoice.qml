import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

// Settings › Voice: the local speech model (download, delete), language, microphone,
// push-to-talk, sending, and instant commands with their bindings.
ColumnLayout {
    id: section
    spacing: 24
    readonly property var dict: ipc.strings
    function t(key, fallback, values) { return Format.tr(dict, key, fallback, values) }

    readonly property string modelId: voice.model
    readonly property var models: voice.status.models || []
    function modelById(id) {
        for (let i = 0; i < models.length; ++i)
            if (models[i].id === id) return models[i]
        return null
    }
    readonly property var current: modelById(modelId)
    // Someone using the small English model: offer the accurate one (its live model is there).
    readonly property var upgrade: {
        if (!current || current.id !== "en" || !current.installed) return null
        for (let i = 0; i < models.length; ++i)
            if (models[i].recommended && models[i].live === "en" && !models[i].installed) return models[i]
        return null
    }
    readonly property var languageOptions: (voice.status.languages || []).map(function (l) {
        return { value: l.code, label: l.name }
    })
    readonly property var deviceOptions: [{ value: "", label: t("VoiceDefaultMic", "System default") }].concat(
        voice.devices.map(function (d) { return { value: d.name, label: d.name + (d["default"] ? " · " + t("VoiceDefaultTag", "default") : "") } }))

    Component.onCompleted: { voice.refresh(); voice.listDevices() }

    // ---- Bindings: a working copy, saved as JSON in the interface settings ------------------
    readonly property var actionOptions: [
        { value: "tap", label: t("VoiceActTap", "Tap a key") },
        { value: "hold", label: t("VoiceActHold", "Hold a key") },
        { value: "release", label: t("VoiceActRelease", "Release keys / stop Pilot") },
        { value: "holdnext", label: t("VoiceActHoldNext", "Hold the next command's key") },
        { value: "click", label: t("VoiceActClick", "Click (left, right, double)") },
        { value: "scroll", label: t("VoiceActScroll", "Scroll (+ up, − down)") },
        { value: "press", label: t("VoiceActPress", "Press the key you name") },
        { value: "type", label: t("VoiceActType", "Type what you say next") }
    ]
    function detailOf(b) {
        if (b["do"] === "tap" || b["do"] === "hold") return b.key || ""
        if (b["do"] === "click") return (b.count || 1) >= 2 ? "double" : (b.button || "left")
        if (b["do"] === "scroll") return String(b.amount || 0)
        return ""
    }
    function withDetail(b, detail) {
        const out = { say: b.say, "do": b["do"] }
        if (b.app) out.app = b.app
        const d = (detail || "").trim()
        if (out["do"] === "tap" || out["do"] === "hold") out.key = d
        else if (out["do"] === "click") { out.button = d === "right" ? "right" : (d === "middle" ? "middle" : "left"); out.count = d === "double" ? 2 : 1 }
        else if (out["do"] === "scroll") out.amount = parseInt(d) || 3
        return out
    }
    readonly property var bindings: {
        try {
            const saved = JSON.parse(ipc.ui.voiceBindings || "[]")
            if (Array.isArray(saved) && saved.length > 0) return saved
        } catch (e) {}
        return voice.status.defaultBindings || []
    }
    function saveBindings(list) { ipc.setUi("voiceBindings", JSON.stringify(list)) }
    function updateBinding(index, change) {
        const list = bindings.slice()
        const b = Object.assign({}, list[index], change)
        list[index] = change.detail !== undefined ? withDetail(b, change.detail) : withDetail(b, detailOf(b))
        saveBindings(list)
    }

    // ---- Model --------------------------------------------------------------------------------
    SettingsCard {
        title: section.t("VoiceModel", "Speech model")
        description: section.t("VoiceModelHelp", "Speech is recognised on this computer with sherpa-onnx. Audio stays in memory and is never recorded or sent anywhere.")

        SettingRow {
            visible: section.upgrade !== null && voice.installing.length === 0
            heading: section.t("VoiceUpgrade", "Understand you much better")
            help: section.t("VoiceUpgradeHelp", "The accurate English model makes far fewer mistakes with accents, casual speech and noisy rooms. Live text and instant commands stay as quick as now.")
            ChipButton {
                iconName: "download"
                primary: true
                text: section.upgrade ? section.t("VoiceDownloadSize", "Download {size}", { size: voice.formatSize(section.upgrade.downloadSize) }) : ""
                onClicked: voice.requestDownload(section.upgrade.id)
            }
        }
        Repeater {
            model: section.models
            delegate: SettingRow {
                required property var modelData
                readonly property bool chosen: modelData.id === section.modelId
                readonly property bool busy: voice.installing === modelData.id
                heading: modelData.label + (modelData.recommended ? "  ·  " + section.t("VoiceRecommended", "recommended") : "") + (chosen ? "  ✓" : "")
                help: modelData.description + "  ·  " + voice.formatSize(modelData.size)
                RowLayout {
                    spacing: 8
                    Rectangle {
                        visible: busy
                        implicitWidth: 140
                        implicitHeight: 6
                        radius: 3
                        color: Theme.active
                        Rectangle {
                            width: parent.width * (voice.downloadTotal > 0 ? Math.min(1, voice.downloadDone / voice.downloadTotal) : 0)
                            height: parent.height
                            radius: 3
                            color: Theme.accent
                        }
                    }
                    ChipButton {
                        visible: busy
                        text: section.t("Cancel", "Cancel")
                        onClicked: voice.cancelInstall()
                    }
                    ChipButton {
                        visible: !busy && modelData.installed && !chosen
                        text: section.t("VoiceUse", "Use")
                        primary: true
                        onClicked: ipc.setUi("voiceModel", modelData.id)
                    }
                    ChipButton {
                        visible: !busy && !modelData.installed
                        iconName: "download"
                        text: section.t("VoiceDownloadSize", "Download {size}", { size: voice.formatSize(modelData.downloadSize) })
                        primary: chosen
                        onClicked: voice.requestDownload(modelData.id)
                    }
                    ChipButton {
                        visible: !busy && modelData.installed
                        iconName: "trash-2"
                        text: section.t("Delete", "Delete")
                        onClicked: voice.remove(modelData.id)
                    }
                }
            }
        }
        SettingRow {
            visible: voice.downloadError.length > 0
            heading: section.t("VoiceDownloadFailed", "The download did not finish")
            help: voice.downloadError
        }
        SettingRow {
            heading: section.t("VoiceEngine", "Speech engine")
            help: "sherpa-onnx " + ((voice.status.engine || {}).version || "") + "  ·  " + voice.formatSize((voice.status.engine || {}).size || 0)
                  + "\n" + (voice.status.dir || "")
            ChipButton {
                enabled: (voice.status.engine || {}).installed === true
                iconName: "trash-2"
                text: section.t("VoiceDeleteAll", "Delete all voice data")
                onClicked: voice.remove("all")
            }
        }
        SettingRow {
            visible: section.current !== null && section.current.languages === true
            heading: section.t("VoiceLanguage", "Language")
            help: section.t("VoiceLanguageHelp", "What you speak. Automatic works for most languages; naming it is a little faster and surer.")
            Select {
                options: section.languageOptions
                value: ipc.ui.voiceLanguage || ""
                implicitWidth: 220
                onPicked: (v) => ipc.setUi("voiceLanguage", v)
            }
        }
    }

    // ---- Listening ------------------------------------------------------------------------------
    SettingsCard {
        title: section.t("VoiceListeningSection", "Listening")
        SettingRow {
            heading: section.t("VoiceMic", "Microphone")
            help: voice.testingMic ? section.t("VoiceTesting", "Listening for a moment…")
                  : voice.micTest.error ? voice.micTest.error
                  : voice.micTest.device ? section.t("VoiceMicResult", "{device}: loudest {db} dB at {rate} Hz{silent}",
                                                     { device: voice.micTest.device, db: voice.micTest.peakDb, rate: voice.micTest.rate,
                                                       silent: voice.micTest.silent ? " — " + section.t("VoiceMicSilent", "only silence; is it muted or blocked?") : "" })
                  : section.t("VoiceMicHelp", "Test opens it for under a second and throws the sound away.")
            RowLayout {
                spacing: 8
                Select {
                    options: section.deviceOptions
                    value: ipc.ui.voiceDevice || ""
                    implicitWidth: 240
                    menuWidth: 320
                    onPicked: (v) => ipc.setUi("voiceDevice", v)
                }
                ChipButton {
                    iconName: "activity"
                    text: section.t("VoiceTest", "Test")
                    onClicked: voice.testMic()
                }
            }
        }
        SettingRow {
            heading: section.t("VoicePtt", "Push to talk")
            help: section.t("VoicePttHelp", "Hold the key while you speak, let go to send. A quick tap keeps listening until you tap again. Works while Serika is in front.")
            Select {
                options: Qt.platform.os === "osx"
                         ? [{ value: "alt+space", label: "⌥ Space" }, { value: "f8", label: "F8" }, { value: "f9", label: "F9" }, { value: "off", label: section.t("Off", "Off") }]
                         : [{ value: "ctrl+space", label: "Ctrl+Space" }, { value: "f8", label: "F8" }, { value: "f9", label: "F9" }, { value: "off", label: section.t("Off", "Off") }]
                value: voice.pttKey
                implicitWidth: 160
                onPicked: (v) => ipc.setUi("voicePtt", v)
            }
        }
        SettingRow {
            heading: section.t("VoiceAutoSend", "Send when I stop talking")
            help: section.t("VoiceAutoSendHelp", "In a chat, a pause sends the message. Off: what you say goes into the message box for you to check (say “send it” to send). With Pilot on it always starts right away.")
            Toggle {
                checked: ipc.ui.voiceAutoSend === true
                onToggled: (v) => ipc.setUi("voiceAutoSend", v)
            }
        }
        SettingRow {
            heading: section.t("VoicePause", "Pause that ends a phrase")
            help: section.t("VoicePauseHelp", "Shorter reacts sooner; longer lets you think mid-sentence.")
            Segmented {
                options: [{ value: "500", label: "0.5 s" }, { value: "700", label: "0.7 s" }, { value: "1000", label: "1 s" }, { value: "1500", label: "1.5 s" }]
                value: String(ipc.ui.voiceEndSilence || 700)
                onPicked: (v) => ipc.setUi("voiceEndSilence", parseInt(v))
            }
        }
    }

    // ---- Instant commands -----------------------------------------------------------------------
    SettingsCard {
        title: section.t("VoiceInstantSection", "Instant commands")
        description: section.t("VoiceInstantHelp", "Short spoken commands press keys at once, with no model in between: say “right” and the Right arrow goes down in a fraction of a second. Anything else still goes to Pilot or the chat.")
        SettingRow {
            heading: section.t("VoiceInstant", "Instant commands while Pilot works")
            help: section.t("VoiceInstantRowHelp", "Commands need a short pause after them, so a sentence that starts with “up” stays a sentence.")
            Toggle {
                checked: ipc.ui.voiceInstant !== false
                onToggled: (v) => ipc.setUi("voiceInstant", v)
            }
        }
        SettingRow {
            heading: section.t("VoiceGame", "Game mode")
            help: section.t("VoiceGameHelp", "Every word you say is a command and nothing goes to the model. Commands fire the moment they are heard. Works without Pilot.")
            Toggle {
                checked: ipc.ui.voiceGame === true
                onToggled: (v) => ipc.setUi("voiceGame", v)
            }
        }
        // The bindings table
        Item {
            Layout.fillWidth: true
            implicitHeight: table.implicitHeight + 24
            ColumnLayout {
                id: table
                anchors.left: parent.left
                anchors.right: parent.right
                anchors.top: parent.top
                anchors.margins: 16
                anchors.topMargin: 8
                spacing: 6
                RowLayout {
                    Layout.fillWidth: true
                    spacing: 8
                    Repeater {
                        model: [
                            { text: section.t("VoiceColSay", "You say"), w: 130 },
                            { text: section.t("VoiceColDo", "It does"), w: 210 },
                            { text: section.t("VoiceColKey", "Key or detail"), w: 110 },
                            { text: section.t("VoiceColApp", "Only in app"), w: 110 }
                        ]
                        delegate: Text {
                            required property var modelData
                            Layout.preferredWidth: modelData.w
                            text: modelData.text
                            color: Theme.textDim
                            font.family: Theme.sans
                            font.pixelSize: 12
                        }
                    }
                    Item { Layout.fillWidth: true }
                }
                Repeater {
                    model: section.bindings
                    delegate: RowLayout {
                        id: bindingRow
                        required property var modelData
                        required property int index
                        Layout.fillWidth: true
                        spacing: 8
                        Cell {
                            Layout.preferredWidth: 130
                            value: bindingRow.modelData.say || ""
                            placeholder: section.t("VoiceSayHint", "a word")
                            onCommitted: (v) => section.updateBinding(bindingRow.index, { say: v })
                        }
                        Select {
                            Layout.preferredWidth: 210
                            implicitHeight: 30
                            options: section.actionOptions
                            value: bindingRow.modelData["do"] || "tap"
                            menuWidth: 260
                            onPicked: (v) => section.updateBinding(bindingRow.index, { "do": v })
                        }
                        Cell {
                            Layout.preferredWidth: 110
                            enabled: ["tap", "hold", "click", "scroll"].indexOf(bindingRow.modelData["do"]) >= 0
                            opacity: enabled ? 1 : 0.4
                            value: section.detailOf(bindingRow.modelData)
                            placeholder: bindingRow.modelData["do"] === "click" ? "left" : (bindingRow.modelData["do"] === "scroll" ? "5" : "ctrl+s")
                            onCommitted: (v) => section.updateBinding(bindingRow.index, { detail: v })
                        }
                        Cell {
                            Layout.preferredWidth: 110
                            value: bindingRow.modelData.app || ""
                            placeholder: section.t("VoiceAnyApp", "any app")
                            onCommitted: (v) => section.updateBinding(bindingRow.index, { app: v })
                        }
                        IconButton {
                            implicitWidth: 28
                            implicitHeight: 28
                            icon: "trash-2"
                            iconSize: 13
                            tip: section.t("Remove", "Remove")
                            onClicked: {
                                const list = section.bindings.slice()
                                list.splice(bindingRow.index, 1)
                                section.saveBindings(list)
                            }
                        }
                        Item { Layout.fillWidth: true }
                    }
                }
                RowLayout {
                    Layout.topMargin: 6
                    spacing: 8
                    ChipButton {
                        iconName: "plus"
                        text: section.t("VoiceAddCommand", "Add command")
                        onClicked: section.saveBindings(section.bindings.concat([{ say: "", "do": "tap", key: "" }]))
                    }
                    ChipButton {
                        iconName: "rotate-ccw"
                        text: section.t("VoiceResetCommands", "Reset to defaults")
                        onClicked: ipc.setUi("voiceBindings", "")
                    }
                    Text {
                        Layout.leftMargin: 6
                        text: section.t("VoiceAppHint", "App: the program's file name, like “eldenring” or “chrome”.")
                        color: Theme.textDim
                        font.family: Theme.sans
                        font.pixelSize: 12
                    }
                }
            }
        }
    }

    // A compact text cell that saves when you press Enter or leave it.
    component Cell: Rectangle {
        id: cell
        property string value: ""
        property string placeholder: ""
        signal committed(string value)
        implicitHeight: 30
        radius: 7
        color: Theme.input
        border.width: 1
        border.color: cellInput.activeFocus ? Theme.accent : Theme.borderSubtle
        TextField {
            id: cellInput
            anchors.fill: parent
            leftPadding: 8
            rightPadding: 8
            text: cell.value
            placeholderText: cell.placeholder
            placeholderTextColor: Theme.textDim
            color: Theme.text
            font.family: Theme.sans
            font.pixelSize: 13
            background: null
            verticalAlignment: TextInput.AlignVCenter
            onEditingFinished: if (text !== cell.value) cell.committed(text.trim())
        }
    }
}
