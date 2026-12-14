import QtQuick
import QtQuick.Controls
import QtQuick.Effects
import QtQuick.Layouts

// What the window shows while Serika starts: the mark, a quiet line that follows real start-up
// (agent, account, models and projects), and a friendly way back when the agent fails.
// It never waits on purpose: when everything is ready it cross-fades into the next page.
Item {
    id: splash
    property string stage: ipc.startupStage
    property real progress: ipc.startupProgress
    property string error: ""
    // The account had loaded before: the agent went away while the app was open.
    property bool lostConnection: false
    signal retryRequested()

    readonly property var dict: ipc.strings
    function t(key, fallback, values) { return Format.tr(dict, key, fallback, values) }
    readonly property bool failed: error.length > 0
    readonly property bool soft: GraphicsInfo.api === GraphicsInfo.Software
    property bool retrying: false
    onFailedChanged: if (!failed) retrying = false

    readonly property string statusText: {
        if (stage === "bridge") return t("SplashStarting", "Starting Serika…")
        if (stage === "account") return t("SplashAccount", "Loading your account…")
        if (stage === "models") return t("SplashModels", "Loading models…")
        if (stage === "projects") return t("SplashProjects", "Opening your projects…")
        if (stage === "sessions") return t("SplashChats", "Loading your chats…")
        return t("SplashReady", "Ready")
    }
    readonly property var problem: {
        const e = error.toLowerCase()
        if (e.indexOf("could not find the serika") >= 0)
            return { title: t("SplashMissingTitle", "Serika's agent is missing"),
                     body: t("SplashMissingBody", "Serika Code runs your chats with its agent (serika), and it was not found next to the app. Reinstalling Serika Code usually fixes this.") }
        if (e.indexOf("could not load your account") >= 0)
            return { title: t("SplashAccountTitle", "Your account didn't load"),
                     body: t("SplashAccountBody", "Serika started, but your account could not be read. Check your connection, then try again.") }
        if (lostConnection)
            return { title: t("SplashLostTitle", "Lost touch with Serika's agent"),
                     body: t("SplashLostBody", "The background agent that runs your chats stopped. Your chats and projects are safe; starting it again picks up where you were.") }
        return { title: t("SplashFailTitle", "Serika couldn't start"),
                 body: t("SplashFailBody", "The background agent that runs your chats didn't start. Your chats and projects are safe.") }
    }

    // Shown only if start-up takes long enough to notice; a fast start is just the mark.
    property bool patient: false
    Timer { interval: 380; running: true; onTriggered: splash.patient = true }

    // Entrance: the mark springs in, the wordmark follows.
    property real inMark: 0
    property real inWord: 0
    ParallelAnimation {
        running: true
        NumberAnimation { target: splash; property: "inMark"; from: 0; to: 1; duration: Theme.reduceMotion ? 0 : 620; easing.type: Easing.OutBack; easing.overshoot: 1.3 }
        SequentialAnimation {
            PauseAnimation { duration: Theme.reduceMotion ? 0 : 110 }
            NumberAnimation { target: splash; property: "inWord"; from: 0; to: 1; duration: Theme.reduceMotion ? 0 : 520; easing.type: Theme.easeEmphasis }
        }
    }

    // Soft glow of the accent behind the mark, breathing slowly.
    Item {
        id: glowHost
        width: 360
        height: 360
        anchors.horizontalCenter: parent.horizontalCenter
        y: brand.y + mark.y + mark.height / 2 - height / 2
        visible: !splash.soft
        opacity: 0.55 * splash.inMark * (splash.failed ? (Theme.light ? 0.25 : 0.4) : 1)
        Behavior on opacity { NumberAnimation { duration: Theme.motionSlow } }
        Rectangle {
            id: glowShape
            anchors.centerIn: parent
            width: 180
            height: 180
            radius: 90
            color: splash.failed ? Theme.danger : Theme.accent
            visible: false
            layer.enabled: true
            Behavior on color { ColorAnimation { duration: Theme.motionSlow } }
        }
        MultiEffect {
            id: glow
            anchors.fill: glowShape
            source: glowShape
            blurEnabled: true
            blur: 1.0
            blurMax: 64
            autoPaddingEnabled: true
            opacity: Theme.light ? 0.35 : 0.5
            SequentialAnimation on scale {
                running: splash.visible && !Theme.reduceMotion
                loops: Animation.Infinite
                NumberAnimation { from: 0.9; to: 1.12; duration: 2200; easing.type: Easing.InOutSine }
                NumberAnimation { from: 1.12; to: 0.9; duration: 2200; easing.type: Easing.InOutSine }
            }
        }
    }

    Column {
        id: brand
        anchors.horizontalCenter: parent.horizontalCenter
        // The error card needs room below the mark, so the mark moves up when it shows.
        readonly property real restY: (splash.height - height) / 2 - 18
        y: splash.failed ? Math.max(40, restY - card.height / 2 - 24) : restY
        Behavior on y { NumberAnimation { duration: Theme.motionSlow + 60; easing.type: Theme.easeEmphasis } }
        spacing: 18

        Image {
            id: mark
            anchors.horizontalCenter: parent.horizontalCenter
            source: "icons/app-logo.svg"
            sourceSize: Qt.size(168, 168)
            width: 76
            height: 76
            smooth: true
            mipmap: true
            opacity: Math.min(1, splash.inMark * 1.4)
            scale: 0.78 + 0.22 * splash.inMark
            transform: Translate { y: (1 - Math.min(1, splash.inMark)) * 10 }
        }
        Row {
            anchors.horizontalCenter: parent.horizontalCenter
            opacity: splash.inWord
            transform: Translate { y: (1 - splash.inWord) * 8 }
            Text {
                text: "serika"
                color: Theme.text
                font.family: Theme.brand
                font.pixelSize: 32
                font.weight: Font.DemiBold
                font.letterSpacing: -0.7
            }
            Text {
                text: " code"
                color: Theme.textDim
                font.family: Theme.brand
                font.pixelSize: 32
                font.letterSpacing: -0.7
            }
        }
    }

    // Start-up line: a thin bar that fills as each part arrives, and what is happening now.
    Column {
        id: status
        anchors.horizontalCenter: parent.horizontalCenter
        y: brand.y + brand.height + 30
        spacing: 12
        opacity: splash.patient && !splash.failed ? 1 : 0
        visible: opacity > 0
        Behavior on opacity { NumberAnimation { duration: Theme.motionSlow; easing.type: Theme.easeOut } }

        Rectangle {
            id: track
            anchors.horizontalCenter: parent.horizontalCenter
            width: 176
            height: 3
            radius: 1.5
            color: Theme.border
            clip: true
            Rectangle {
                id: fill
                height: parent.height
                radius: 1.5
                width: Math.max(10, parent.width * splash.progress)
                color: Theme.accent
                Behavior on width { NumberAnimation { duration: 480; easing.type: Easing.OutCubic } }
            }
            // A highlight that keeps moving while something is still loading.
            Rectangle {
                width: 48
                height: parent.height
                visible: !Theme.reduceMotion && splash.progress < 1
                gradient: Gradient {
                    orientation: Gradient.Horizontal
                    GradientStop { position: 0; color: "transparent" }
                    GradientStop { position: 0.5; color: Qt.rgba(1, 1, 1, Theme.light ? 0.55 : 0.35) }
                    GradientStop { position: 1; color: "transparent" }
                }
                NumberAnimation on x {
                    running: status.visible && !Theme.reduceMotion
                    from: -48
                    to: 176
                    duration: 1300
                    loops: Animation.Infinite
                    easing.type: Easing.InOutQuad
                }
            }
        }
        Text {
            id: statusLabel
            anchors.horizontalCenter: parent.horizontalCenter
            text: splash.statusText
            color: Theme.textSecondary
            font.family: Theme.sans
            font.pixelSize: 13
            // A small lift each time the step changes.
            onTextChanged: if (!Theme.reduceMotion) bump.restart()
            NumberAnimation { id: bump; target: statusLabel; property: "opacity"; from: 0.25; to: 1; duration: 260; easing.type: Easing.OutCubic }
        }
    }

    // Something went wrong: say what, show the detail, offer to start again.
    Rectangle {
        id: card
        anchors.horizontalCenter: parent.horizontalCenter
        y: brand.y + brand.height + 30
        width: Math.min(480, splash.width - 48)
        height: cardBody.implicitHeight + 44
        radius: 16
        color: Theme.card
        border.width: 1
        border.color: Theme.border
        opacity: splash.failed ? 1 : 0
        visible: opacity > 0
        scale: splash.failed ? 1 : 0.97
        transform: Translate { y: splash.failed ? 0 : 12; Behavior on y { NumberAnimation { duration: Theme.motionSlow; easing.type: Theme.easeEmphasis } } }
        Behavior on opacity { NumberAnimation { duration: Theme.motionBase; easing.type: Theme.easeOut } }
        Behavior on scale { NumberAnimation { duration: Theme.motionSlow; easing.type: Theme.easeEmphasis } }

        ColumnLayout {
            id: cardBody
            anchors.left: parent.left
            anchors.right: parent.right
            anchors.top: parent.top
            anchors.margins: 22
            spacing: 16

            RowLayout {
                Layout.fillWidth: true
                spacing: 14
                Rectangle {
                    Layout.alignment: Qt.AlignTop
                    implicitWidth: 38
                    implicitHeight: 38
                    radius: 12
                    color: Theme.dangerSoft
                    Icon { anchors.centerIn: parent; name: splash.lostConnection ? "wifi-off" : "alert-triangle"; size: 19; color: Theme.danger }
                }
                ColumnLayout {
                    Layout.fillWidth: true
                    spacing: 4
                    Text {
                        Layout.fillWidth: true
                        text: splash.problem.title
                        color: Theme.text
                        font.family: Theme.sans
                        font.pixelSize: 16
                        font.weight: Font.DemiBold
                        wrapMode: Text.WordWrap
                    }
                    Text {
                        Layout.fillWidth: true
                        text: splash.problem.body
                        color: Theme.textSecondary
                        font.family: Theme.sans
                        font.pixelSize: 13
                        lineHeight: 1.15
                        wrapMode: Text.WordWrap
                    }
                }
            }

            // The detail, as the agent reported it: selectable and easy to copy into a report.
            Rectangle {
                Layout.fillWidth: true
                implicitHeight: Math.min(132, detail.implicitHeight + 40)
                radius: 10
                color: Theme.code
                border.width: 1
                border.color: Theme.borderSubtle
                Text {
                    id: detailLabel
                    x: 12
                    y: 9
                    text: splash.t("Details", "Details")
                    color: Theme.textDim
                    font.family: Theme.sans
                    font.pixelSize: 11
                    font.weight: Font.Medium
                    font.capitalization: Font.AllUppercase
                    font.letterSpacing: 0.6
                }
                IconButton {
                    id: copyButton
                    anchors.right: parent.right
                    anchors.top: parent.top
                    anchors.margins: 4
                    implicitWidth: 26
                    implicitHeight: 26
                    icon: copied.running ? "check" : "copy"
                    iconSize: 13
                    tip: splash.t("CopyDetails", "Copy details")
                    onClicked: { ipc.copyText(splash.error); copied.restart() }
                    Timer { id: copied; interval: 1400 }
                }
                Flickable {
                    anchors.fill: parent
                    anchors.topMargin: 28
                    anchors.leftMargin: 12
                    anchors.rightMargin: 12
                    anchors.bottomMargin: 10
                    contentHeight: detail.implicitHeight
                    clip: true
                    boundsBehavior: Flickable.StopAtBounds
                    TextEdit {
                        id: detail
                        width: parent.width
                        text: splash.error
                        readOnly: true
                        selectByMouse: true
                        wrapMode: TextEdit.Wrap
                        color: Theme.textSecondary
                        selectionColor: Theme.accent
                        selectedTextColor: "white"
                        font.family: Theme.mono
                        font.pixelSize: 12
                    }
                }
            }

            RowLayout {
                Layout.fillWidth: true
                spacing: 10
                Text {
                    Layout.fillWidth: true
                    text: splash.t("SplashDoctorHint", "Still stuck? Run serika doctor in a terminal.")
                    color: Theme.textDim
                    font.family: Theme.sans
                    font.pixelSize: 12
                    wrapMode: Text.WordWrap
                }
                AccentButton {
                    implicitHeight: 38
                    leftPadding: 18
                    rightPadding: 18
                    text: splash.retrying ? splash.t("SplashRetrying", "Starting…") : splash.t("TryAgain", "Try again")
                    enabled: !splash.retrying
                    onClicked: { splash.retrying = true; splash.retryRequested() }
                }
            }
        }
    }

    // Retry from the keyboard too.
    Keys.onReturnPressed: if (failed && !retrying) { retrying = true; retryRequested() }
    Keys.onEnterPressed: if (failed && !retrying) { retrying = true; retryRequested() }
    focus: failed

    Text {
        anchors.horizontalCenter: parent.horizontalCenter
        anchors.bottom: parent.bottom
        anchors.bottomMargin: 22
        text: ipc.version.length > 0 ? "v" + ipc.version : ""
        color: Theme.textDim
        opacity: splash.inWord * 0.8
        font.family: Theme.sans
        font.pixelSize: 11
    }
}
