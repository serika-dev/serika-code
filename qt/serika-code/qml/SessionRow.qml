import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

// One thread: click to open, ✓ to settle it (done; it moves to the settled shelf), ⋯ or a
// right-click for move, pin, snooze, rename and delete. Double-click (or F2) renames. Drag it
// onto a folder to move it there.
Rectangle {
    id: row
    property string sessionId: ""
    property string title: ""
    property bool active: false
    property int indent: 0
    property string time: ""
    property bool editing: false
    property bool draft: false           // a new chat with no message yet
    property bool unsent: false          // text typed but not sent
    property string state: "active"      // active, working, settled or snoozed (Format.threadState)
    property bool pinned: false
    property bool shared: false          // shared to serika.dev (Settings › Remote)
    property int snoozedUntil: 0         // unix seconds
    property bool unread: false          // a reply came in since you last had it open
    property string snippet: ""          // where a search matched inside the chat
    property string projectPath: ""      // the folder this chat runs in
    property bool moving: false          // the menu shows folders to move the chat to
    property bool focused: false         // the sidebar's keyboard cursor is on this row
    property bool lifted: false          // being dragged: the row stays as a faint placeholder
    // The sidebar (for dragging the chat onto a folder); null means the row cannot be dragged.
    property Item host: null
    readonly property bool canDrag: host !== null && host.groupBy === "projects" && !draft && !editing
    readonly property bool settled: state === "settled"
    readonly property bool snoozed: state === "snoozed"
    readonly property bool menuOpen: menu !== null && menu.opened
    readonly property bool hot: !lifted && (area.containsMouse || menuButton.hovered || menuOpen || stopButton.hovered || settleButton.hovered)
    readonly property var dict: ipc.strings
    // "running", "waiting" (for your approval), "done" (finished while you were elsewhere) or ""
    readonly property string live: ipc.liveChats[sessionId] || ""
    readonly property bool working: live === "running" || live === "waiting"

    implicitHeight: snippet.length > 0 ? 52 : 34
    radius: 8
    // A settled thread reads as done: quieter, until you hover it.
    opacity: lifted ? 0.35 : (settled && !active && !hot ? 0.62 : 1)
    Behavior on opacity { NumberAnimation { duration: Theme.motionFast } }
    color: active ? Theme.active : (hot ? Theme.hover : "transparent")
    border.width: focused ? 1 : 0
    border.color: Qt.rgba(Theme.accent.r, Theme.accent.g, Theme.accent.b, 0.7)

    function beginEdit() {
        if (draft) return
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
    // The menu is made the first time it opens: most rows never need one, and a list of
    // hundreds of chats scrolls faster without them.
    property Popover menu: null
    function openMenu(atX, atY) {
        if (menu === null) menu = menuComponent.createObject(row)
        if (atX === undefined) {
            menu.x = row.width - menu.width - 4
            menu.y = row.height + 2
        } else {
            menu.x = Math.min(atX, row.width - 40)
            menu.y = atY + 2
        }
        menu.open()
    }
    function toggleSettled() {
        if (draft) return
        if (settled) ipc.settleSession(sessionId, false)
        else ipc.settleAndAdvance(sessionId)
    }

    // Pinned marker before the title
    Icon {
        id: pinMark
        visible: row.pinned && !row.editing
        anchors.left: parent.left
        anchors.leftMargin: 9 + row.indent
        anchors.verticalCenter: titleText.verticalCenter
        name: "pin"
        size: 12
        color: Theme.accentSecondary
    }
    // Shared to serika.dev: watched and answered from the web
    Icon {
        id: sharedMark
        visible: row.shared && !row.editing
        anchors.left: parent.left
        anchors.leftMargin: 9 + row.indent + (row.pinned ? 16 : 0)
        anchors.verticalCenter: titleText.verticalCenter
        name: "radio"
        size: 12
        color: Theme.accentSecondary
    }
    // Normal row
    Text {
        id: titleText
        visible: !row.editing
        anchors.left: parent.left
        anchors.leftMargin: 10 + row.indent + (row.pinned ? 16 : 0) + (row.shared ? 16 : 0)
        anchors.right: parent.right
        anchors.rightMargin: row.hot ? (settleButton.visible || stopButton.visible ? 64 : 36)
                           : (row.live.length > 0 || unreadDot.visible ? 32 : (draftTag.visible ? draftTag.width + 14 : (timeLabel.visible ? timeLabel.implicitWidth + 18 : 10)))
        anchors.verticalCenter: parent.verticalCenter
        anchors.verticalCenterOffset: row.snippet.length > 0 ? -9 : 0
        text: row.title.length > 0 ? row.title : Format.t(row.dict, "NewChat")
        elide: Text.ElideRight
        color: row.active || row.hot || row.unread ? Theme.text : Theme.textSecondary
        font.weight: row.unread && !row.active ? Font.DemiBold : Font.Normal
        font.italic: row.draft && row.title.length === 0
        font.family: Theme.sans
        font.pixelSize: 14
    }
    // Where the search matched inside the chat
    Text {
        visible: row.snippet.length > 0 && !row.editing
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
        visible: (row.draft || row.unsent) && !row.editing && row.live.length === 0 && !row.hot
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
        visible: !row.editing && row.time.length > 0 && row.live.length === 0 && !draftTag.visible && !unreadDot.visible && !row.hot
        anchors.right: parent.right
        anchors.rightMargin: 10
        anchors.verticalCenter: titleText.verticalCenter
        // A snoozed thread says when it comes back instead of when it last changed.
        text: row.snoozed && row.snoozedUntil > 0 ? Format.tr(row.dict, "SnoozedUntilShort", "until {when}", { when: Format.wakeLabel(row.snoozedUntil) }) : row.time
        color: Theme.textDim
        font.family: Theme.sans
        font.pixelSize: 12
        font.features: { "tnum": 1 }
    }
    // Live state on the right: spinner while it works, amber when it needs you, a dot when it
    // finished while you were in another chat.
    Item {
        visible: !row.editing && row.live.length > 0 && !row.hot
        anchors.right: parent.right
        anchors.rightMargin: 11
        anchors.verticalCenter: titleText.verticalCenter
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
        visible: row.unread && !row.active && !row.draft && !row.settled && row.live.length === 0 && !row.editing && !row.hot
        anchors.right: parent.right
        anchors.rightMargin: 14
        anchors.verticalCenter: titleText.verticalCenter
        width: 8
        height: 8
        radius: 4
        color: Theme.accent
    }
    MouseArea {
        id: area
        anchors.fill: parent
        visible: !row.editing
        hoverEnabled: true
        acceptedButtons: Qt.LeftButton | Qt.RightButton
        cursorShape: row.host !== null && row.host.dragKind === "chat" ? Qt.ClosedHandCursor : Qt.PointingHandCursor
        // Past a few pixels a press becomes a drag; the list must not take the gesture over.
        preventStealing: dragging
        property point pressedAt
        property bool dragging: false
        property bool armed: false
        onPressed: (mouse) => {
            if (mouse.button === Qt.RightButton) {
                row.openMenu(mouse.x, mouse.y)
                return
            }
            pressedAt = Qt.point(mouse.x, mouse.y)
            armed = row.canDrag
            dragging = false
        }
        onPositionChanged: (mouse) => {
            if (!armed || !(mouse.buttons & Qt.LeftButton)) return
            const p = mapToItem(row.host, mouse.x, mouse.y)
            if (!dragging) {
                if (Math.abs(mouse.x - pressedAt.x) + Math.abs(mouse.y - pressedAt.y) < 6) return
                dragging = true
                row.host.beginChatDrag(row.sessionId, row.title.length > 0 ? row.title : Format.t(row.dict, "NewChat"), row.projectPath, p)
            }
            row.host.moveDrag(p)
        }
        onReleased: (mouse) => {
            if (dragging) {
                row.host.endDrag(true)
                // Swallow the click this release would make.
                Qt.callLater(function () { area.dragging = false })
            }
            armed = false
        }
        onCanceled: {
            if (dragging) row.host.endDrag(false)
            dragging = false
            armed = false
        }
        onClicked: (mouse) => {
            if (dragging || mouse.button !== Qt.LeftButton) return
            ipc.openSession(row.sessionId)
            if (row.host !== null) row.host.cursorTo("session:" + row.sessionId)
        }
        onDoubleClicked: (mouse) => { if (mouse.button === Qt.LeftButton && !row.draft) row.beginEdit() }
        // The full title when it does not fit.
        ToolTip.visible: containsMouse && titleText.truncated && !row.menuOpen && !pressed
        ToolTip.delay: 900
        ToolTip.text: row.title
    }
    // Settle (✓) an open thread, or bring a settled one back
    IconButton {
        id: settleButton
        visible: !row.draft && !row.working && !row.editing && row.hot
        anchors.right: menuButton.left
        anchors.verticalCenter: titleText.verticalCenter
        implicitWidth: 28
        implicitHeight: 28
        icon: row.settled ? "rotate-ccw" : "check"
        iconSize: 14
        tip: row.settled ? Format.tr(row.dict, "Reopen", "Reopen") : Format.tr(row.dict, "SettleThread", "Settle (done)") + "  E"
        onClicked: row.toggleSettled()
    }
    // Stop a chat that is running in the background without opening it
    IconButton {
        id: stopButton
        visible: row.working && !row.editing && row.hot
        anchors.right: menuButton.left
        anchors.verticalCenter: titleText.verticalCenter
        implicitWidth: 28
        implicitHeight: 28
        icon: "square"
        iconSize: 12
        tip: Format.tr(row.dict, "StopChat", "Stop")
        onClicked: ipc.stopChat(row.sessionId)
    }
    IconButton {
        id: menuButton
        visible: !row.editing && row.hot
        anchors.right: parent.right
        anchors.rightMargin: 4
        anchors.verticalCenter: titleText.verticalCenter
        implicitWidth: 28
        implicitHeight: 28
        icon: "more-horizontal"
        iconSize: 16
        active: row.menuOpen
        onClicked: row.menuOpen ? row.menu.close() : row.openMenu()
    }

    Component {
        id: menuComponent
        Popover {
            id: popup
            parent: row
            width: 236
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
                        onTriggered: { popup.close(); ipc.moveSession(row.sessionId, modelData.path) }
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
                    kbd: "E"
                    onTriggered: { popup.close(); row.toggleSettled() }
                }
                MenuRow {
                    visible: !row.draft && !row.moving
                    icon: "pin"
                    label: row.pinned ? Format.tr(row.dict, "Unpin", "Unpin") : Format.tr(row.dict, "Pin", "Pin to top")
                    onTriggered: { popup.close(); ipc.pinSession(row.sessionId, !row.pinned) }
                }
                MenuRow {
                    visible: row.snoozed && !row.moving
                    icon: "sun"
                    label: Format.tr(row.dict, "WakeNow", "Wake up now")
                    onTriggered: { popup.close(); ipc.snoozeSession(row.sessionId, 0) }
                }
                // Snooze: hide until then; it comes back early if it needs you.
                Repeater {
                    model: row.draft || row.working || row.moving || !popup.visible ? [] : Format.snoozePresets()
                    delegate: MenuRow {
                        required property var modelData
                        icon: "clock"
                        label: Format.tr(row.dict, "SnoozeUntil", "Snooze: {when}", { when: modelData.label })
                        onTriggered: { popup.close(); ipc.snoozeSession(row.sessionId, modelData.until) }
                    }
                }
                MenuDivider { visible: !row.draft && !row.moving }
                MenuRow {
                    visible: !row.draft && !row.moving
                    icon: "edit-2"
                    label: Format.t(row.dict, "Rename")
                    kbd: "F2"
                    onTriggered: { popup.close(); row.beginEdit() }
                }
                MenuRow {
                    visible: !row.draft && !row.moving
                    icon: "copy"
                    label: Format.tr(row.dict, "CopyTitle", "Copy title")
                    onTriggered: { popup.close(); ipc.copyText(row.title) }
                }
                // Deletes at once; the toast that follows can bring it back for a few seconds.
                MenuRow {
                    visible: !row.moving
                    icon: "trash-2"
                    label: Format.t(row.dict, "Delete")
                    kbd: "Del"
                    danger: true
                    onTriggered: { popup.close(); ipc.deleteSession(row.sessionId) }
                }
            }
        }
    }

    // Rename
    TextField {
        id: editor
        visible: row.editing
        anchors.fill: parent
        anchors.margins: 2
        color: Theme.text
        selectionColor: Theme.accent
        font.family: Theme.sans
        font.pixelSize: 14
        maximumLength: 100
        leftPadding: 8 + row.indent
        background: Rectangle { radius: 6; color: Theme.input; border.width: 1; border.color: Theme.accent }
        onAccepted: row.commitEdit()
        onActiveFocusChanged: if (!activeFocus && row.editing) row.commitEdit()
        Keys.onEscapePressed: row.editing = false
    }

    Behavior on color { ColorAnimation { duration: Theme.motionFast } }
}
