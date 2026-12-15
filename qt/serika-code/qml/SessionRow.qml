import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

// One thread: click to open, ✓ to settle it (done; it moves to the settled shelf), ⋯ for
// rename, pin, snooze and delete. Double-click renames.
Rectangle {
    id: row
    property string sessionId: ""
    property string title: ""
    property bool active: false
    property int indent: 0
    property string time: ""
    property bool editing: false
    property bool confirming: false
    property bool draft: false           // a new chat with no message yet
    property bool unsent: false          // text typed but not sent
    property string state: "active"      // active, working, settled or snoozed (Format.threadState)
    property bool pinned: false
    property int snoozedUntil: 0         // unix seconds
    property bool unread: false          // a reply came in since you last had it open
    property string snippet: ""          // where a search matched inside the chat
    property string projectPath: ""      // the folder this chat runs in
    property bool moving: false          // the menu shows folders to move the chat to
    readonly property bool settled: state === "settled"
    readonly property bool snoozed: state === "snoozed"
    readonly property bool hot: area.containsMouse || menuButton.hovered || menu.opened || stopButton.hovered || settleButton.hovered
    readonly property var dict: ipc.strings
    // "running", "waiting" (for your approval), "done" (finished while you were elsewhere) or ""
    readonly property string live: ipc.liveChats[sessionId] || ""
    readonly property bool working: live === "running" || live === "waiting"

    implicitHeight: snippet.length > 0 ? 52 : 36
    radius: 8
    // A settled thread reads as done: quieter, until you hover it.
    opacity: settled && !active && !hot ? 0.62 : 1
    Behavior on opacity { NumberAnimation { duration: Theme.motionFast } }
    color: confirming ? Theme.dangerSoft : (active ? Theme.active : (area.containsMouse || menuButton.hovered ? Theme.hover : "transparent"))

    function beginEdit() {
        confirming = false
        editing = true
        editor.text = row.title
        editor.forceActiveFocus()
        editor.selectAll()
    }
    function commitEdit() {
        const next = editor.text.trim()
        editing = false
        if (next.length > 0 && next !== row.title)
            ipc.renameSession(row.sessionId, next)
    }

    // Pinned marker before the title
    Icon {
        id: pinMark
        visible: row.pinned && !row.editing && !row.confirming
        anchors.left: parent.left
        anchors.leftMargin: 8 + row.indent
        anchors.verticalCenter: parent.verticalCenter
        name: "pin"
        size: 12
        color: Theme.accentSecondary
    }
    // Normal row
    Text {
        visible: !row.editing && !row.confirming
        anchors.left: parent.left
        anchors.leftMargin: 10 + row.indent + (row.pinned ? 16 : 0)
        anchors.right: parent.right
        anchors.rightMargin: row.hot ? (settleButton.visible || row.working ? 64 : 36)
                           : (row.live.length > 0 || unreadDot.visible ? 34 : (draftTag.visible ? draftTag.width + 14 : (row.time.length > 0 ? timeLabel.implicitWidth + 18 : 10)))
        anchors.verticalCenter: parent.verticalCenter
        anchors.verticalCenterOffset: row.snippet.length > 0 ? -9 : 0
        text: row.title.length > 0 ? row.title : Format.t(row.dict, "NewChat")
        elide: Text.ElideRight
        color: row.active || area.containsMouse || row.unread ? Theme.text : Theme.textSecondary
        font.weight: row.unread && !row.active ? Font.DemiBold : Font.Normal
        font.italic: row.draft && row.title.length === 0
        font.family: Theme.sans
        font.pixelSize: 14
    }
    // Where the search matched inside the chat
    Text {
        visible: row.snippet.length > 0 && !row.editing && !row.confirming
        anchors.left: parent.left
        anchors.leftMargin: 10 + row.indent
        anchors.right: parent.right
        anchors.rightMargin: 10
        anchors.verticalCenter: parent.verticalCenter
        anchors.verticalCenterOffset: 10
        text: row.snippet
        elide: Text.ElideRight
        color: Theme.textDim
        font.family: Theme.sans
        font.pixelSize: 12
    }
    // Draft marker: a tag for a new chat, a pencil for unsent text in an existing chat
    Rectangle {
        id: draftTag
        visible: (row.draft || row.unsent) && !row.editing && !row.confirming && row.live.length === 0 && !(area.containsMouse || menuButton.hovered || menu.opened)
        anchors.right: parent.right
        anchors.rightMargin: 8
        anchors.verticalCenter: parent.verticalCenter
        width: row.draft ? draftText.implicitWidth + 12 : 20
        height: 18
        radius: 6
        color: row.draft ? Theme.accentSoft : "transparent"
        Text {
            id: draftText
            visible: row.draft
            anchors.centerIn: parent
            text: Format.tr(row.dict, "Draft", "Draft")
            color: Theme.accentSecondary
            font.family: Theme.sans
            font.pixelSize: 10
            font.weight: Font.DemiBold
        }
        Icon { visible: !row.draft; anchors.centerIn: parent; name: "edit-2"; size: 12; color: Theme.accentSecondary }
    }
    Text {
        id: timeLabel
        visible: !row.editing && !row.confirming && row.time.length > 0 && row.live.length === 0 && !draftTag.visible && !unreadDot.visible && !row.hot
        anchors.right: parent.right
        anchors.rightMargin: 10
        anchors.verticalCenter: parent.verticalCenter
        // A snoozed thread says when it comes back instead of when it last changed.
        text: row.snoozed && row.snoozedUntil > 0 ? Format.tr(row.dict, "SnoozedUntilShort", "until {when}", { when: Format.wakeLabel(row.snoozedUntil) }) : row.time
        color: Theme.textDim
        font.family: Theme.sans
        font.pixelSize: 12
    }
    // Live state on the right: spinner while it works, amber when it needs you, a dot when it
    // finished while you were in another chat.
    Item {
        visible: !row.editing && !row.confirming && row.live.length > 0 && !(area.containsMouse || menuButton.hovered || menu.opened || stopButton.hovered)
        anchors.right: parent.right
        anchors.rightMargin: 12
        anchors.verticalCenter: parent.verticalCenter
        width: 16
        height: 16
        Icon {
            id: spinner
            anchors.centerIn: parent
            visible: row.live === "running"
            name: "loader"
            size: 14
            color: Theme.accentSecondary
            RotationAnimator on rotation { running: spinner.visible; from: 0; to: 360; duration: 1000; loops: Animation.Infinite }
        }
        Rectangle {
            anchors.centerIn: parent
            visible: row.live === "waiting"
            width: 9
            height: 9
            radius: 4.5
            color: Theme.warning
            SequentialAnimation on scale {
                running: row.live === "waiting"
                loops: Animation.Infinite
                NumberAnimation { to: 1.35; duration: 560; easing.type: Easing.InOutSine }
                NumberAnimation { to: 1.0; duration: 560; easing.type: Easing.InOutSine }
            }
        }
        Rectangle {
            anchors.centerIn: parent
            visible: row.live === "done"
            width: 8
            height: 8
            radius: 4
            color: Theme.accent
        }
        HoverHandler { id: liveHover }
        ToolTip.visible: liveHover.hovered
        ToolTip.delay: 300
        ToolTip.text: row.live === "running" ? Format.tr(row.dict, "ChatWorking", "Working in the background")
                    : row.live === "waiting" ? Format.tr(row.dict, "ChatWaiting", "Waiting for your approval")
                    : Format.tr(row.dict, "ChatDone", "New reply")
    }
    // New reply since you last had it open (kept across restarts)
    Rectangle {
        id: unreadDot
        visible: row.unread && !row.active && !row.draft && !row.settled && row.live.length === 0 && !row.editing && !row.confirming && !row.hot
        anchors.right: parent.right
        anchors.rightMargin: 15
        anchors.verticalCenter: parent.verticalCenter
        width: 8
        height: 8
        radius: 4
        color: Theme.accent
    }
    MouseArea {
        id: area
        anchors.fill: parent
        visible: !row.editing && !row.confirming
        hoverEnabled: true
        cursorShape: Qt.PointingHandCursor
        onClicked: ipc.openSession(row.sessionId)
        onDoubleClicked: if (!row.draft) row.beginEdit()
    }
    // Settle (✓) an open thread, or bring a settled one back
    IconButton {
        id: settleButton
        visible: !row.draft && !row.working && !row.editing && !row.confirming && row.hot
        anchors.right: menuButton.left
        anchors.verticalCenter: parent.verticalCenter
        implicitWidth: 28
        implicitHeight: 28
        icon: row.settled ? "rotate-ccw" : "check"
        iconSize: 14
        tip: row.settled ? Format.tr(row.dict, "Reopen", "Reopen") : Format.tr(row.dict, "SettleThread", "Settle (done)")
        onClicked: row.settled ? ipc.settleSession(row.sessionId, false) : ipc.settleAndAdvance(row.sessionId)
    }
    // Stop a chat that is running in the background without opening it
    IconButton {
        id: stopButton
        visible: row.working && !row.editing && !row.confirming && row.hot
        anchors.right: menuButton.left
        anchors.verticalCenter: parent.verticalCenter
        implicitWidth: 28
        implicitHeight: 28
        icon: "square"
        iconSize: 12
        tip: Format.tr(row.dict, "StopChat", "Stop")
        onClicked: ipc.stopChat(row.sessionId)
    }
    IconButton {
        id: menuButton
        visible: !row.editing && !row.confirming && row.hot
        anchors.right: parent.right
        anchors.rightMargin: 4
        anchors.verticalCenter: parent.verticalCenter
        implicitWidth: 28
        implicitHeight: 28
        icon: "more-horizontal"
        iconSize: 16
        active: menu.opened
        onClicked: menu.opened ? menu.close() : menu.open()

        Popover {
            id: menu
            x: menuButton.width - width
            y: menuButton.height + 4
            width: 230
            onClosed: row.moving = false
            contentItem: ColumnLayout {
                spacing: 0
                // "Move to…" turns the menu into a list of your other folders.
                MenuRow {
                    visible: row.moving
                    icon: "chevron-left"
                    label: Format.tr(row.dict, "MoveTo", "Move to…")
                    onTriggered: row.moving = false
                }
                MenuDivider { visible: row.moving }
                Repeater {
                    model: row.moving ? ipc.projects.filter(function (p) {
                        return p.exists !== false && !Format.samePath(p.path, row.projectPath)
                    }) : []
                    delegate: MenuRow {
                        required property var modelData
                        icon: modelData.pinned ? "pin" : "folder"
                        label: modelData.name
                        onTriggered: { menu.close(); ipc.moveSession(row.sessionId, modelData.path) }
                    }
                }
                MenuRow {
                    visible: !row.moving && !row.draft && ipc.projects.length > 1
                    icon: "folder"
                    label: Format.tr(row.dict, "MoveTo", "Move to…")
                    onTriggered: row.moving = true
                }
                MenuRow {
                    visible: !row.draft && !row.moving
                    icon: row.settled ? "rotate-ccw" : "check-circle"
                    label: row.settled ? Format.tr(row.dict, "Reopen", "Reopen") : Format.tr(row.dict, "SettleThread", "Settle (done)")
                    onTriggered: { menu.close(); row.settled ? ipc.settleSession(row.sessionId, false) : ipc.settleAndAdvance(row.sessionId) }
                }
                MenuRow {
                    visible: !row.draft && !row.moving
                    icon: "pin"
                    label: row.pinned ? Format.tr(row.dict, "Unpin", "Unpin") : Format.tr(row.dict, "Pin", "Pin to top")
                    onTriggered: { menu.close(); ipc.pinSession(row.sessionId, !row.pinned) }
                }
                MenuRow {
                    visible: row.snoozed && !row.moving
                    icon: "sun"
                    label: Format.tr(row.dict, "WakeNow", "Wake up now")
                    onTriggered: { menu.close(); ipc.snoozeSession(row.sessionId, 0) }
                }
                // Snooze: hide until then; it comes back early if it needs you.
                Repeater {
                    model: row.draft || row.working || row.moving ? [] : Format.snoozePresets()
                    delegate: MenuRow {
                        required property var modelData
                        icon: "clock"
                        label: Format.tr(row.dict, "SnoozeUntil", "Snooze: {when}", { when: modelData.label })
                        onTriggered: { menu.close(); ipc.snoozeSession(row.sessionId, modelData.until) }
                    }
                }
                MenuDivider { visible: !row.draft && !row.moving }
                MenuRow { visible: !row.draft && !row.moving; icon: "edit-2"; label: Format.t(row.dict, "Rename"); onTriggered: { menu.close(); row.beginEdit() } }
                // Deletes at once; the toast that follows can bring it back for a few seconds.
                MenuRow { visible: !row.moving; icon: "trash-2"; label: Format.t(row.dict, "Delete"); danger: true; onTriggered: { menu.close(); ipc.deleteSession(row.sessionId) } }
            }
        }
    }

    // Rename
    TextField {
        id: editor
        visible: row.editing
        anchors.fill: parent
        anchors.margins: 3
        color: Theme.text
        selectionColor: Theme.accent
        font.family: Theme.sans
        font.pixelSize: 14
        maximumLength: 100
        leftPadding: 8
        background: Rectangle { radius: 6; color: Theme.input; border.width: 1; border.color: Theme.border }
        onAccepted: row.commitEdit()
        onActiveFocusChanged: if (!activeFocus && row.editing) row.commitEdit()
        Keys.onEscapePressed: row.editing = false
    }

    // Delete confirmation
    RowLayout {
        visible: row.confirming
        anchors.fill: parent
        anchors.leftMargin: 10
        anchors.rightMargin: 4
        spacing: 2
        Text {
            Layout.fillWidth: true
            text: Format.t(row.dict, "DeleteConfirm", { title: row.title })
            elide: Text.ElideRight
            color: Theme.danger
            font.family: Theme.sans
            font.pixelSize: 13
        }
        IconButton {
            implicitWidth: 28
            implicitHeight: 28
            icon: "check"
            iconSize: 16
            danger: true
            onClicked: { row.confirming = false; ipc.deleteSession(row.sessionId) }
        }
        IconButton {
            implicitWidth: 28
            implicitHeight: 28
            icon: "x"
            iconSize: 16
            onClicked: row.confirming = false
        }
    }

    Behavior on color { ColorAnimation { duration: Theme.motionFast } }
}
