import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

// Settings › Voice: the local speech model (download, delete), language, microphone,
// push-to-talk, sending, "Hey Serika", spoken replies, the optional Fish Audio cloud voice
// (key, phone call), and instant commands with their bindings.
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

    Component.onCompleted: { voice.refresh(); voice.listDevices(); speech.refresh(); speech.listLocalVoices(); speech.listSerikaVoices() }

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

    // ---- "Hey Serika" -------------------------------------------------------------------------
    SettingsCard {
        title: section.t("VoiceWakeSection", "“Hey Serika”")
        description: section.t("VoiceWakeHelp", "Say “Hey Serika” and what you want, without touching anything. The microphone stays open while this is on, but speech is recognised on this computer and nothing is shown, kept or sent until it hears its name.")
        SettingRow {
            heading: section.t("VoiceWake", "Listen for “Hey Serika”")
            help: !voice.ready ? section.t("VoiceWakeNeedsModel", "Download an English speech model above first.")
                  : voice.wakeArmed ? section.t("VoiceWakeArmed", "Listening for “Hey Serika” now. The dot on the microphone button shows it.")
                  : voice.listening && voice.wakeEnabled ? section.t("VoiceWakeAwake", "Listening to you now.")
                  : section.t("VoiceWakeRowHelp", "Light on the processor: the speech model only runs while someone is talking.")
            Toggle {
                checked: ipc.ui.voiceWake === true
                onToggled: (v) => ipc.setUi("voiceWake", v)
            }
        }
        SettingRow {
            heading: section.t("RunInBackground", "Keep running in the background")
            help: keepAlive.trayAvailable
                  ? section.t("RunInBackgroundTray", "Closing the window keeps Serika in the notification area, so “Hey Serika”, calls and spoken replies keep working. Click its icon to open it; right-click to quit.")
                  : section.t("RunInBackgroundMin", "Closing the window minimizes it instead, so “Hey Serika”, calls and spoken replies keep working.")
            Toggle {
                checked: ipc.ui.runInBackground === true
                onToggled: (v) => ipc.setUi("runInBackground", v)
            }
        }
        SettingRow {
            heading: section.t("VoiceWakePilot", "Use the computer when asked")
            help: section.t("VoiceWakePilotHelp", "When a request needs the screen, mouse or keyboard (“Hey Serika, open my downloads folder”), Serika Pilot turns on and does it. Questions stay in the chat.")
            Tag { text: section.t("VoiceAutomatic", "Automatic") }
        }
    }

    // ---- Spoken replies -------------------------------------------------------------------------
    SettingsCard {
        title: section.t("SpeechSection", "Spoken replies")
        description: section.t("SpeechHelp", "Serika reads her answers aloud, a sentence at a time as they arrive. She stops when you start talking or press Stop. Headphones keep her voice out of the microphone.")
        SettingRow {
            heading: section.t("SpeechOn", "Speak replies")
            help: speech.error.length > 0 ? speech.error
                  : speech.engine === "fish" ? section.t("SpeechFishNote", "With Fish Audio (cloud): the reply's text is sent to Fish Audio to be spoken.")
                  : speech.engine === "serika" ? section.t("SpeechSerikaNote", "With Fish Audio, included with Serika+ (cloud): the reply's text goes through serika.dev to Fish Audio and counts toward your allowance.")
                  : section.t("SpeechLocalNote", "With this computer's own voice. Nothing leaves the computer.")
            RowLayout {
                spacing: 8
                ChipButton {
                    visible: speech.speaking
                    iconName: "square"
                    text: section.t("SpeechStop", "Stop")
                    onClicked: speech.stop()
                }
                Toggle {
                    checked: ipc.ui.speakReplies === true
                    onToggled: (v) => ipc.setUi("speakReplies", v)
                }
            }
        }
        SettingRow {
            heading: section.t("SpeechEngine", "Voice")
            help: section.t("SpeechEngineHelp", "Automatic uses your Fish Audio key when one is saved below, then Fish Audio included with Serika+, otherwise this computer's voice.")
            Select {
                options: [
                    { value: "auto", label: section.t("SpeechAuto", "Automatic") },
                    { value: "serika", label: section.t("SpeechSerika", "Serika+ (Fish Audio, included)") },
                    { value: "fish", label: section.t("SpeechFish", "Fish Audio (your key)") },
                    { value: "local", label: section.t("SpeechLocal", "This computer's voice") }
                ]
                value: ipc.ui.speechEngine || "auto"
                implicitWidth: 240
                menuWidth: 300
                onPicked: (v) => ipc.setUi("speechEngine", v)
            }
        }
        SettingRow {
            visible: speech.engine !== "local"
            heading: section.t("SpeechFishVoice", "Fish Audio voice")
            help: section.t("SpeechFishVoiceHelp", "Fish Audio's voices, your serika.dev voices and public serika.dev voices, or paste a Fish voice ID. Also used for calls. Your own serika.dev voices play through Serika+.")
            RowLayout {
                spacing: 8
                Select {
                    id: voicePick
                    // Fish Audio's voices, then serika.dev's (yours first), then a pasted ID.
                    readonly property var known: speech.fishVoices.map(function (v) { return { value: v.id, label: v.name } })
                        .concat(speech.serikaVoices.map(function (v) {
                            return { value: v.id, label: v.name + "  ·  " + (v.own ? section.t("SpeechYourVoice", "your voice") : "serika.dev") }
                        }))
                    readonly property string chosen: speech.fishVoice
                    readonly property bool listed: chosen.length === 0 || known.some(function (o) { return o.value === chosen })
                    options: known.concat([{ value: "custom", label: section.t("SpeechCustomVoice", "Voice ID…") }])
                    value: listed ? chosen : "custom"
                    implicitWidth: 200
                    menuWidth: 300
                    onPicked: (v) => { if (v !== "custom") ipc.setUi("speechFishVoice", v); else customVoice.visible = true }
                }
                Cell {
                    id: customVoice
                    visible: !voicePick.listed
                    Layout.preferredWidth: 200
                    value: visible ? speech.fishVoice : ""
                    placeholder: section.t("SpeechVoiceIdHint", "voice ID")
                    onCommitted: (v) => ipc.setUi("speechFishVoice", v)
                }
            }
        }
        SettingRow {
            visible: speech.engine === "fish"
            heading: section.t("SpeechFishModel", "Fish Audio model")
            help: section.t("SpeechFishModelHelp", "S3 Pro costs about $15 per million characters spoken. The free tier has fair-use limits.")
            Select {
                options: speech.fishModels.map(function (m) { return { value: m.id, label: m.label } })
                value: ipc.ui.speechFishModel || "s3-pro"
                implicitWidth: 240
                menuWidth: 280
                onPicked: (v) => ipc.setUi("speechFishModel", v)
            }
        }
        SettingRow {
            visible: speech.engine === "local"
            heading: section.t("SpeechLocalVoice", "System voice")
            help: speech.localSupported ? section.t("SpeechLocalVoiceHelp", "The voices installed on this computer.")
                  : section.t("SpeechNoLocal", "No system voice was found. On Linux, install speech-dispatcher or eSpeak NG.")
            Select {
                options: [{ value: "", label: section.t("SpeechDefaultVoice", "Default") }].concat(speech.localVoices.map(function (n) { return { value: n, label: n } }))
                value: ipc.ui.speechLocalVoice || ""
                implicitWidth: 240
                menuWidth: 320
                onPicked: (v) => ipc.setUi("speechLocalVoice", v)
            }
        }
        SettingRow {
            heading: section.t("SpeechPreview", "Hear it")
            help: section.t("SpeechPreviewHelp", "Speaks one sentence with the voice above.")
            ChipButton {
                iconName: "play"
                text: section.t("SpeechPreviewButton", "Preview")
                enabled: speech.engine === "local" ? speech.localSupported : (speech.engine === "serika" ? speech.included : speech.keySet)
                onClicked: speech.preview()
            }
        }
    }

    // ---- Fish Audio (cloud) -------------------------------------------------------------------
    SettingsCard {
        title: section.t("FishSection", "Fish Audio (cloud audio)")
        description: section.t("FishHelp", "Optional. With Fish Audio, Serika speaks with natural voices and you can talk with her like a phone call. Audio and text then go to Fish Audio (fish.audio); the speech model above stays on this computer and is used otherwise.")
        SettingRow {
            heading: section.t("FishSerikaPlus", "Included with Serika+")
            help: speech.included ? section.t("FishSerikaPlusOn", "Your Serika+ plan includes Fish Audio voices and calls, no key needed. They count toward your plan's allowance.")
                  : section.t("FishSerikaPlusOff", "Serika+ includes Fish Audio voices and calls, no key needed. Or use your own Fish Audio key below.")
            Tag {
                accent: speech.included
                text: speech.included ? section.t("FishIncluded", "Included") : "Serika+"
            }
        }
        SettingRow {
            heading: section.t("FishKey", "API key")
            help: speech.savingKey ? section.t("FishKeySaving", "Saving…")
                  : speech.keySet ? section.t("FishKeySet", "Saved in the system credential store. It is never shown again.")
                  : section.t("FishKeyHelp", "Your own key is used before Serika+. It is kept in the system credential store.")
            RowLayout {
                spacing: 8
                ChipButton {
                    visible: !speech.keySet
                    text: section.t("FishGetKey", "Get a key")
                    onClicked: Qt.openUrlExternally(speech.signupUrl)
                }
                Rectangle {
                    visible: !speech.keySet
                    implicitWidth: 220
                    implicitHeight: 30
                    radius: 7
                    color: Theme.input
                    border.width: 1
                    border.color: keyInput.activeFocus ? Theme.accent : Theme.borderSubtle
                    TextField {
                        id: keyInput
                        anchors.fill: parent
                        leftPadding: 8
                        rightPadding: 8
                        echoMode: TextInput.Password
                        placeholderText: section.t("FishKeyHint", "Paste your API key")
                        placeholderTextColor: Theme.textDim
                        color: Theme.text
                        font.family: Theme.sans
                        font.pixelSize: 13
                        background: null
                        verticalAlignment: TextInput.AlignVCenter
                        onAccepted: { speech.setKey(text); text = "" }
                    }
                }
                ChipButton {
                    visible: !speech.keySet
                    primary: true
                    iconName: "key"
                    text: section.t("Save", "Save")
                    enabled: keyInput.text.trim().length > 0 && !speech.savingKey
                    onClicked: { speech.setKey(keyInput.text); keyInput.text = "" }
                }
                ChipButton {
                    visible: speech.keySet
                    iconName: "trash-2"
                    text: section.t("FishKeyRemove", "Remove key")
                    onClicked: speech.clearKey()
                }
            }
        }
        SettingRow {
            heading: section.t("VoiceEngine", "When you talk")
            help: ipc.ui.voiceEngine === "fish"
                  ? section.t("VoiceEngineFishHelp", "Phone call: the microphone button starts a call. Your voice streams to Fish Audio, which hears when you have finished, speaks Serika's reply, and stops the moment you talk over her. About $1 per hour of call; it hangs up after five quiet minutes.")
                  : section.t("VoiceEngineLocalHelp", "Your speech is recognised on this computer with the model above.")
            RowLayout {
                spacing: 8
                Tag {
                    visible: ipc.ui.voiceEngine === "fish"
                    accent: true
                    text: section.t("CloudAudio", "Cloud audio")
                }
                Segmented {
                    options: [{ value: "local", label: section.t("VoiceEngineLocal", "On this computer") },
                              { value: "fish", label: section.t("VoiceEngineFish", "Fish Audio call") }]
                    value: ipc.ui.voiceEngine === "fish" ? "fish" : "local"
                    onPicked: (v) => ipc.setUi("voiceEngine", v)
                }
            }
        }
        SettingRow {
            visible: ipc.ui.voiceEngine === "fish"
            heading: section.t("VoiceCallLanguage", "Language Serika speaks on calls")
            help: section.t("VoiceCallLanguageHelp", "You can speak any language; this is the one she answers in.")
            Select {
                options: speech.callLanguages.map(function (code) {
                    const names = { en: "English", zh: "中文", ja: "日本語", es: "Español", pt: "Português", fr: "Français", de: "Deutsch", ko: "한국어" }
                    return { value: code, label: names[code] || code }
                })
                value: ipc.ui.voiceCallLanguage || "en"
                implicitWidth: 160
                onPicked: (v) => ipc.setUi("voiceCallLanguage", v)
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
