import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

// Serika Pilot's floating control pill: what Pilot is doing, Pause/Resume, Stop, mouse speed, a
// message box to redirect it mid-task, its approvals (consent, reviews before consequential
// steps), and Clear for drawings left on the screen after a run.
// Always on top, never steals focus (except while you type a message), and kept out of
// screenshots like the overlay.
Window {
    id: pill
    readonly property var dict: ipc.strings
    function tr(key, fallback, args) { return Format.tr(dict, key, fallback, args) }

    readonly property rect area: pilot.screenRect
    // The pill hops to the bottom when Pilot is about to click right under it.
    property bool atBottom: false
    property bool showSpeed: false
    property bool typing: false
    readonly property var approval: pilot.approval
    readonly property bool asking: approval.id !== undefined

    width: 560
    height: card.implicitHeight + 28
    x: area.x + Math.round((area.width - width) / 2)
    y: atBottom ? area.y + area.height - height - 64 : area.y + 10
    color: "transparent"
    flags: Qt.FramelessWindowHint | Qt.WindowStaysOnTopHint | Qt.Tool | Qt.WindowDoesNotAcceptFocus | Qt.NoDropShadowWindowHint
    transientParent: null
    title: "Serika Pilot"
    // Also up for voice alone: game mode, or an instant command that just fired.
    readonly property bool voiceOnly: !pilot.showing && voice.hud
    visible: pilot.showing || voice.hud
    onVisibleChanged: {
        if (visible) pilot.prepareWindow(pill, false)
        else { typing = false; showSpeed = false }
    }

    Connections {
        target: pilot
        function onTargetChanged() {
            const t = pilot.target
            if (t.x === undefined) return
            const px = pill.area.x + t.x * pill.area.width
            const py = pill.area.y + t.y * pill.area.height
            const margin = 48
            if (px > pill.x - margin && px < pill.x + pill.width + margin && py > pill.y - margin && py < pill.y + pill.height + margin)
                pill.atBottom = !pill.atBottom
        }
        function onStateChanged() { if (!pilot.armed) { pill.atBottom = false; pill.stepTime = "" } }
    }

    // How long the last step took (Pilot's timing events), shown small and dim under the status.
    property string stepTime: ""
    Connections {
        target: ipc
        function onPilotEvent(event) {
            if (event.kind !== "timing") return
            pill.stepTime = pill.tr("PilotStepTime", "step {s} s · model {m} s", {
                s: ((event.stepMs || 0) / 1000).toFixed(1),
                m: ((event.modelDoneMs || 0) / 1000).toFixed(1)
            })
        }
    }

    // Seconds until Allow can be pressed, so a review is read rather than clicked through.
    property int wait: 0
    Timer {
        interval: 200
        repeat: true
        running: pill.asking
        triggeredOnStart: true
        onTriggered: {
            const delay = pill.approval.delayMs || 0
            const shown = pill.approval.shownAt || Date.now()
            pill.wait = Math.max(0, Math.ceil((delay - (Date.now() - shown)) / 1000))
        }
    }

    readonly property color glass: "#f2131316"
    readonly property color line: "#26ffffff"
    readonly property color ink: "#f4f4f5"
    readonly property color inkDim: "#a1a1aa"

    Rectangle {
        id: card
        x: 14
        y: 10
        width: parent.width - 28
        implicitHeight: body.implicitHeight + 24
        radius: 22
        color: pill.glass
        border.width: 1
        border.color: pilot.paused ? "#66f59e0b" : Qt.rgba(Theme.accent.r, Theme.accent.g, Theme.accent.b, 0.45)
        Behavior on implicitHeight { NumberAnimation { duration: 180; easing.type: Easing.OutCubic } }

        // A thin accent line along the top while Pilot works.
        Rectangle {
            anchors.top: parent.top
            anchors.horizontalCenter: parent.horizontalCenter
            anchors.topMargin: 1
            width: parent.width - 2 * parent.radius
            height: 2
            radius: 1
            visible: pilot.active && !pilot.paused
            gradient: Gradient {
                orientation: Gradient.Horizontal
                GradientStop { position: 0; color: "transparent" }
                GradientStop { position: 0.5; color: Theme.accent }
                GradientStop { position: 1; color: "transparent" }
            }
        }

        ColumnLayout {
            id: body
            anchors.left: parent.left
            anchors.right: parent.right
            anchors.top: parent.top
            anchors.margins: 12
            anchors.leftMargin: 14
            anchors.rightMargin: 12
            spacing: 10

            // ---- Status row ------------------------------------------------------------------
            RowLayout {
                Layout.fillWidth: true
                spacing: 12
                PilotMark { size: 30; busy: pilot.active && !pilot.paused && !pill.asking; paused: pilot.paused }
                ColumnLayout {
                    Layout.fillWidth: true
                    spacing: 1
                    RowLayout {
                        spacing: 6
                        Text {
                            text: "Serika Pilot"
                            color: pill.inkDim
                            font.family: Theme.sans
                            font.pixelSize: 12
                            font.weight: Font.DemiBold
                        }
                        Rectangle {
                            visible: pilot.mode === "read_only" || pilot.mode === "restricted"
                            implicitWidth: modeText.implicitWidth + 10
                            implicitHeight: 16
                            radius: 8
                            color: "#1fffffff"
                            Text {
                                id: modeText
                                anchors.centerIn: parent
                                text: pilot.mode === "read_only" ? pill.tr("PilotLookOnly", "Look and point only") : pill.tr("PilotAsksEach", "Asks before each step")
                                color: pill.inkDim
                                font.family: Theme.sans
                                font.pixelSize: 10
                            }
                        }
                    }
                    Text {
                        Layout.fillWidth: true
                        text: pill.voiceOnly ? (voice.gameMode ? pill.tr("VoiceGameMode", "Game mode") : pill.tr("VoiceCommands", "Voice commands"))
                              : (!pilot.armed && pilot.hasInk && !pill.asking) ? pill.tr("PilotDrawingsLeft", "Serika's drawings stay until you clear them")
                              : pilot.paused && pilot.pausedBy === "agent" ? pill.tr("PilotYourTurn", "Your turn")
                              : pilot.paused ? pill.tr("PilotYouHaveControl", "You have control")
                              : pill.asking ? pill.tr("PilotWaitingForYou", "Waiting for you")
                              : (pilot.status.length > 0 ? pilot.status : pill.tr("PilotWorking", "Working…"))
                        elide: Text.ElideRight
                        color: pill.ink
                        font.family: Theme.sans
                        font.pixelSize: 15
                        font.weight: Font.Medium
                    }
                    Text {
                        Layout.fillWidth: true
                        visible: pill.stepTime.length > 0 && pilot.armed
                        text: pill.stepTime
                        elide: Text.ElideRight
                        color: pill.inkDim
                        font.family: Theme.sans
                        font.pixelSize: 11
                    }
                }
                // Voice: talk to Pilot (redirect it, or say "stop").
                PillIcon {
                    icon: "mic"
                    tip: voice.listening ? pill.tr("VoiceStop", "Stop listening") : pill.tr("VoiceTalk", "Talk")
                    on: voice.listening
                    visible: pilot.armed || voice.listening || voice.hud
                    onClicked: voice.toggle()
                }
                PillIcon {
                    visible: !pill.voiceOnly && pilot.armed
                    icon: "sliders"
                    tip: pill.tr("PilotMouseSpeed", "Mouse speed")
                    on: pill.showSpeed
                    onClicked: pill.showSpeed = !pill.showSpeed
                }
                PillIcon {
                    icon: "message-square"
                    tip: pill.tr("PilotTell", "Tell Pilot something")
                    on: pill.typing
                    visible: pilot.armed
                    onClicked: {
                        pill.typing = !pill.typing
                        pilot.setActivatable(pill, pill.typing)
                        if (pill.typing) noteField.forceActiveFocus()
                    }
                }
                // Drawings left from a run: clear them (also while Pilot works on something new).
                PillIcon {
                    icon: "x"
                    tip: pill.tr("PilotClearDrawings", "Clear drawings")
                    visible: pilot.hasInk && pilot.armed
                    onClicked: pilot.clearDrawings()
                }
                PillButton {
                    visible: pilot.hasInk && !pilot.armed && !pill.asking
                    text: pill.tr("PilotClearDrawings", "Clear drawings")
                    icon: "x"
                    primary: true
                    onClicked: pilot.clearDrawings()
                }
                PillButton {
                    visible: pilot.armed && pilot.active && !pilot.paused && !pill.asking
                    text: pill.tr("PilotPause", "Pause")
                    icon: "pause"
                    onClicked: pilot.pause()
                }
                PillButton {
                    visible: pilot.paused
                    text: pill.tr("PilotResume", "Resume")
                    icon: "play"
                    primary: true
                    onClicked: pilot.resume()
                }
                PillButton {
                    visible: pilot.armed
                    text: pill.tr("PilotStop", "Stop")
                    icon: "square"
                    danger: true
                    onClicked: pilot.stop()
                }
            }

            // ---- Notice (took over, press Esc again, stopped) --------------------------------
            Text {
                Layout.fillWidth: true
                visible: pilot.notice.length > 0
                text: pilot.notice
                wrapMode: Text.WordWrap
                color: pilot.paused ? "#fbbf24" : Qt.lighter(Theme.accent, 1.35)
                font.family: Theme.sans
                font.pixelSize: 13
            }

            // ---- Voice: level, what is being said, and the last instant command ---------------
            RowLayout {
                id: voiceRow
                Layout.fillWidth: true
                visible: voice.listening || voice.hud
                spacing: 10
                VoiceMeter {
                    level: voice.level
                    active: voice.speaking && voice.listening
                    color: Qt.lighter(Theme.accent, 1.3)
                    barHeight: 18
                }
                Text {
                    Layout.fillWidth: true
                    text: voice.loading ? pill.tr("VoiceLoading", "Loading the voice model…")
                          : voice.partial.length > 0 ? voice.partial
                          : voice.listening ? (voice.gameMode ? pill.tr("VoiceSayCommand", "Say a command: “right”, “jump”, “stop”…")
                                                              : pill.tr("VoicePilotHint", "Listening: talk to redirect Pilot, “stop” stops it"))
                          : ""
                    elide: Text.ElideLeft
                    color: voice.partial.length > 0 ? pill.ink : pill.inkDim
                    font.family: Theme.sans
                    font.pixelSize: 13
                    font.italic: voice.speaking
                }
                // The last instant command, e.g. "→ Right", flashes when it fires.
                Rectangle {
                    id: instantChip
                    visible: voice.instantLabel.length > 0 && voice.hud
                    implicitWidth: instantText.implicitWidth + 18
                    implicitHeight: 26
                    radius: 13
                    color: Qt.rgba(Theme.accent.r, Theme.accent.g, Theme.accent.b, 0.30)
                    border.width: 1
                    border.color: Qt.rgba(Theme.accent.r, Theme.accent.g, Theme.accent.b, 0.7)
                    Text {
                        id: instantText
                        anchors.centerIn: parent
                        text: voice.instantLabel
                        color: "white"
                        font.family: Theme.sans
                        font.pixelSize: 13
                        font.weight: Font.DemiBold
                    }
                    SequentialAnimation {
                        id: instantFlash
                        NumberAnimation { target: instantChip; property: "scale"; from: 1.18; to: 1; duration: 220; easing.type: Easing.OutBack }
                    }
                    Connections {
                        target: voice
                        function onInstantChanged() { if (voice.hud) instantFlash.restart() }
                    }
                }
            }

            // ---- Mouse speed -----------------------------------------------------------------
            RowLayout {
                Layout.fillWidth: true
                visible: pill.showSpeed
                spacing: 10
                Text { text: pill.tr("PilotSlower", "Slower"); color: pill.inkDim; font.family: Theme.sans; font.pixelSize: 12 }
                Slider {
                    id: speed
                    Layout.fillWidth: true
                    from: 0.25
                    to: 4.0
                    stepSize: 0.05
                    value: pilot.speed
                    onMoved: pilot.setSpeed(value)
                    background: Rectangle {
                        x: speed.leftPadding
                        y: speed.topPadding + speed.availableHeight / 2 - height / 2
                        width: speed.availableWidth
                        height: 4
                        radius: 2
                        color: "#33ffffff"
                        Rectangle {
                            width: speed.visualPosition * parent.width
                            height: parent.height
                            radius: 2
                            color: Theme.accent
                        }
                    }
                    handle: Rectangle {
                        x: speed.leftPadding + speed.visualPosition * (speed.availableWidth - width)
                        y: speed.topPadding + speed.availableHeight / 2 - height / 2
                        width: 16
                        height: 16
                        radius: 8
                        color: "white"
                        border.width: 2
                        border.color: Theme.accent
                    }
                }
                Text { text: pill.tr("PilotFaster", "Faster"); color: pill.inkDim; font.family: Theme.sans; font.pixelSize: 12 }
                // The far end is Instant: the cursor jumps instead of gliding.
                Text {
                    text: pilot.speed >= 4 ? pill.tr("PilotInstant", "Instant") : pilot.speed.toFixed(1) + "×"
                    color: pilot.speed >= 4 ? Qt.lighter(Theme.accent, 1.35) : pill.ink
                    font.family: Theme.sans
                    font.pixelSize: 12
                    Layout.preferredWidth: 48
                }
            }

            // ---- Redirect mid-task -----------------------------------------------------------
            Rectangle {
                Layout.fillWidth: true
                visible: pill.typing
                implicitHeight: 38
                radius: 12
                color: "#1affffff"
                border.width: 1
                border.color: noteField.activeFocus ? Theme.accent : pill.line
                RowLayout {
                    anchors.fill: parent
                    anchors.leftMargin: 12
                    anchors.rightMargin: 6
                    TextField {
                        id: noteField
                        Layout.fillWidth: true
                        placeholderText: pill.tr("PilotNoteHint", "Redirect Pilot, e.g. “use the blue button instead”")
                        placeholderTextColor: pill.inkDim
                        color: pill.ink
                        font.family: Theme.sans
                        font.pixelSize: 14
                        background: null
                        onAccepted: send()
                        Keys.onEscapePressed: { pill.typing = false; pilot.setActivatable(pill, false) }
                        function send() {
                            if (text.trim().length === 0) return
                            pilot.sendNote(text)
                            text = ""
                            pill.typing = false
                            pilot.setActivatable(pill, false)
                        }
                    }
                    PillIcon { icon: "send"; tip: pill.tr("Send", "Send"); onClicked: noteField.send() }
                }
            }

            // ---- Approval: consent, a review, or a supervised step ---------------------------
            Rectangle {
                Layout.fillWidth: true
                visible: pill.asking
                implicitHeight: ask.implicitHeight + 24
                radius: 16
                color: "#14ffffff"
                border.width: 1
                border.color: pill.approval.destructive ? "#55f43f5e" : pill.line
                ColumnLayout {
                    id: ask
                    anchors.left: parent.left
                    anchors.right: parent.right
                    anchors.top: parent.top
                    anchors.margins: 12
                    spacing: 8
                    RowLayout {
                        spacing: 8
                        Icon {
                            name: pill.approval.purpose === "consent" ? "monitor" : (pill.approval.purpose === "confirm" ? "alert-triangle" : "shield")
                            size: 16
                            color: pill.approval.purpose === "confirm" ? "#fbbf24" : Qt.lighter(Theme.accent, 1.3)
                        }
                        Text {
                            Layout.fillWidth: true
                            text: pill.approval.title || ""
                            wrapMode: Text.WordWrap
                            color: pill.ink
                            font.family: Theme.sans
                            font.pixelSize: 15
                            font.weight: Font.DemiBold
                        }
                    }
                    Text {
                        Layout.fillWidth: true
                        text: pill.approval.detail || ""
                        wrapMode: Text.WordWrap
                        color: pill.approval.purpose === "confirm" ? pill.ink : pill.inkDim
                        font.family: Theme.sans
                        font.pixelSize: 13
                        lineHeight: 1.15
                    }
                    RowLayout {
                        Layout.fillWidth: true
                        Layout.topMargin: 2
                        spacing: 8
                        Item { Layout.fillWidth: true }
                        PillButton {
                            text: pill.approval.purpose === "consent" ? pill.tr("PilotNotNow", "Not now") : pill.tr("PilotDeny", "Don't")
                            onClicked: pilot.answer(false)
                        }
                        PillButton {
                            primary: true
                            enabled: pill.wait === 0
                            text: pill.wait > 0 ? pill.tr("PilotAllowIn", "Allow ({n})", { n: pill.wait })
                                  : (pill.approval.purpose === "consent" ? pill.tr("PilotAllowControl", "Allow control") : pill.tr("PilotAllow", "Allow"))
                            onClicked: pilot.answer(true)
                        }
                    }
                }
            }

            // ---- What this computer needs first (macOS permissions, Wayland) -----------------
            Repeater {
                model: pilot.issues
                delegate: RowLayout {
                    required property var modelData
                    Layout.fillWidth: true
                    spacing: 10
                    Icon { name: "alert-circle"; size: 16; color: "#fbbf24"; Layout.alignment: Qt.AlignTop }
                    ColumnLayout {
                        Layout.fillWidth: true
                        spacing: 2
                        Text { Layout.fillWidth: true; text: modelData.text || ""; wrapMode: Text.WordWrap; color: pill.ink; font.family: Theme.sans; font.pixelSize: 13; font.weight: Font.DemiBold }
                        Text { Layout.fillWidth: true; text: modelData.fix || ""; wrapMode: Text.WordWrap; color: pill.inkDim; font.family: Theme.sans; font.pixelSize: 12 }
                    }
                    PillButton {
                        visible: (modelData.url || "").length > 0
                        text: pill.tr("PilotOpenSettings", "Open Settings")
                        onClicked: { pilot.requestPermissions(); pilot.openUrl(modelData.url) }
                    }
                }
            }

            // ---- How to stop -----------------------------------------------------------------
            Text {
                Layout.fillWidth: true
                visible: pilot.armed
                text: pilot.paused
                      ? pill.tr("PilotPausedHint", "Pilot waits until you press Resume. Esc Esc or Stop ends the task.")
                      : pill.tr("PilotStopHint", "Esc Esc to stop · move the mouse to take over")
                horizontalAlignment: Text.AlignHCenter
                color: pill.inkDim
                font.family: Theme.sans
                font.pixelSize: 11
            }
        }
    }

    component PillIcon: Rectangle {
        id: pi
        property string icon: ""
        property string tip: ""
        property bool on: false
        signal clicked()
        implicitWidth: 32
        implicitHeight: 32
        radius: 10
        color: on ? Qt.rgba(Theme.accent.r, Theme.accent.g, Theme.accent.b, 0.28) : (piArea.containsMouse ? "#1fffffff" : "transparent")
        Icon { anchors.centerIn: parent; name: pi.icon; size: 15; color: pi.on ? "white" : pill.inkDim }
        MouseArea { id: piArea; anchors.fill: parent; hoverEnabled: true; cursorShape: Qt.PointingHandCursor; onClicked: pi.clicked() }
        ToolTip.visible: piArea.containsMouse && tip.length > 0
        ToolTip.delay: 500
        ToolTip.text: tip
    }

    component PillButton: Rectangle {
        id: pb
        property string text: ""
        property string icon: ""
        property bool primary: false
        property bool danger: false
        signal clicked()
        implicitWidth: pbRow.implicitWidth + 24
        implicitHeight: 32
        radius: 11
        opacity: enabled ? 1 : 0.5
        color: danger ? (pbArea.containsMouse ? "#e11d48" : "#be123c")
               : primary ? (pbArea.containsMouse ? Qt.lighter(Theme.accent, 1.1) : Theme.accent)
               : (pbArea.containsMouse ? "#2affffff" : "#1affffff")
        Row {
            id: pbRow
            anchors.centerIn: parent
            spacing: 6
            Icon { visible: pb.icon.length > 0; name: pb.icon; size: 12; color: "white"; anchors.verticalCenter: parent.verticalCenter }
            Text { text: pb.text; color: "white"; font.family: Theme.sans; font.pixelSize: 13; font.weight: Font.DemiBold; anchors.verticalCenter: parent.verticalCenter }
        }
        MouseArea { id: pbArea; anchors.fill: parent; hoverEnabled: true; enabled: pb.enabled; cursorShape: Qt.PointingHandCursor; onClicked: pb.clicked() }
    }
}
