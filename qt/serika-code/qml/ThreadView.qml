import QtQuick
import QtQuick.Controls

ListView {
    id: thread
    // Wheel up leaves the bottom; the next streamed token will not drag the view back.
    SmoothWheel {
        flickable: thread
        onScrolled: (dy) => { if (dy > 0) { follow.stop(); thread.stick = false } }
        onSettled: thread.stick = thread.atYEnd
    }
    property bool stick: true
    // Long user messages the reader opened, by turn index (kept while their row scrolls away)
    property var openTurns: ({})
    function toggleTurn(i) {
        const m = Object.assign({}, openTurns)
        m[i] = !m[i]
        stick = false
        openTurns = m
    }
    clip: true
    spacing: 0
    model: ipc.turns
    boundsBehavior: Flickable.StopAtBounds
    cacheBuffer: 2000
    topMargin: 8
    bottomMargin: 24
    // Wheel scrolling glides instead of jumping a fixed step.
    flickDeceleration: 3200
    maximumFlickVelocity: 4200

    delegate: TurnItem {}

    // New messages rise into place; the rest glide out of the way.
    add: Transition {
        ParallelAnimation {
            NumberAnimation { property: "opacity"; from: 0; to: 1; duration: Theme.motionSlow; easing.type: Theme.easeOut }
            NumberAnimation { property: "y"; from: ViewTransition.destination.y + 14; duration: Theme.motionSlow; easing.type: Theme.easeEmphasis }
        }
    }
    displaced: Transition { NumberAnimation { properties: "y"; duration: Theme.motionBase; easing.type: Theme.easeOut } }

    ScrollBar.vertical: ScrollBar { policy: ScrollBar.AsNeeded; width: 8 }

    // While a reply streams the view eases after the newest line instead of snapping to it
    // on every batch of tokens. Anything else (a chat opened, a turn folded) still snaps.
    readonly property real endY: Math.max(originY - topMargin, originY + contentHeight + bottomMargin - height)
    onContentHeightChanged: {
        if (!stick) return
        if (ipc.running && !Theme.reduceMotion && count > 0 && !dragging && !flicking) Qt.callLater(followEnd)
        else Qt.callLater(positionViewAtEnd)
    }
    function followEnd() {
        if (!stick) return
        const to = endY
        if (Math.abs(to - contentY) < 1) return
        // Far behind (a big paste, a long tool result): jump most of the way, then ease.
        if (to - contentY > height) contentY = to - height * 0.25
        follow.to = to
        follow.restart()
    }
    NumberAnimation {
        id: follow
        target: thread
        property: "contentY"
        duration: 140
        easing.type: Easing.OutQuad
    }
    onDraggingChanged: if (dragging) follow.stop()
    onMovementEnded: stick = atYEnd || Math.abs(contentY - endY) < 4
    onCountChanged: if (count > 0 && ipc.running) { stick = true }

    function glideToEnd() {
        const from = contentY
        positionViewAtEnd()
        const to = contentY
        if (Math.abs(to - from) < 2) return
        contentY = from
        glide.from = from
        glide.to = to
        glide.restart()
        stick = true
    }
    NumberAnimation {
        id: glide
        target: thread
        property: "contentY"
        duration: Theme.motionSlow
        easing.type: Theme.easeEmphasis
        onFinished: thread.positionViewAtEnd()
    }

    Connections {
        target: ipc
        function onTurnsReloaded() { follow.stop(); thread.openTurns = ({}); thread.stick = true; Qt.callLater(thread.positionViewAtEnd) }
        function onRunningChanged() {
            if (ipc.running) thread.stick = true
            // The reply is done: settle exactly on the end once its footer has been laid out.
            else if (thread.stick) Qt.callLater(thread.followEnd)
        }
    }


    // Back to the newest message
    Rectangle {
        id: jump
        readonly property bool wanted: !thread.stick && !thread.atYEnd && thread.contentHeight > thread.height
        parent: thread
        anchors.horizontalCenter: parent.horizontalCenter
        y: parent.height - height - (wanted ? 16 : -height)
        z: 10
        width: jumpRow.implicitWidth + 26
        height: 34
        radius: 17
        opacity: wanted ? 1 : 0
        visible: opacity > 0.01
        color: jumpArea.containsMouse ? Theme.active : Theme.raised
        border.width: 1
        border.color: Theme.border
        Behavior on opacity { NumberAnimation { duration: Theme.motionBase; easing.type: Theme.easeOut } }
        Behavior on y { NumberAnimation { duration: Theme.motionBase; easing.type: Theme.easeEmphasis } }
        Behavior on color { ColorAnimation { duration: Theme.motionFast } }
        Row {
            id: jumpRow
            anchors.centerIn: parent
            spacing: 6
            Icon { anchors.verticalCenter: parent.verticalCenter; name: "arrow-down"; size: 14; color: Theme.text }
            Text {
                anchors.verticalCenter: parent.verticalCenter
                text: ipc.running ? Format.tr(ipc.strings, "FollowReply", "Follow reply") : Format.tr(ipc.strings, "JumpToLatest", "Jump to latest")
                color: Theme.text
                font.family: Theme.sans
                font.pixelSize: 12
                font.weight: Font.Medium
            }
        }
        MouseArea {
            id: jumpArea
            anchors.fill: parent
            hoverEnabled: true
            cursorShape: Qt.PointingHandCursor
            onClicked: thread.glideToEnd()
        }
    }
}
