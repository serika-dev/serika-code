import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

// A folder (project) heading in the sidebar. The arrow folds it; the rest of the row switches to
// it. Drag it up or down to reorder (into the Pinned group to pin it); a chat dragged onto it
// moves there. "+" starts a chat in it, ⋯ or a right-click opens its menu.
Rectangle {
    id: head
    property var r: ({})
    property Item host: null              // the Sidebar
    property bool focused: false          // the keyboard cursor is on this row
    readonly property var dict: ipc.strings
    readonly property bool dropTarget: host !== null && host.dragKind === "chat" && host.dropPath === r.path
    readonly property bool busy: host !== null && host.dragKind !== ""
    readonly property bool menuOpen: menu !== null && menu.opened
    readonly property bool hot: !busy && !renaming && (headHover.hovered || menuOpen)
    function tr(key, fallback, values) { return Format.tr(dict, key, fallback, values) }

    implicitHeight: 34
    radius: 8
    // The project you are in stands out; the others light up on hover.
    color: r.placeholder ? Qt.rgba(Theme.accent.r, Theme.accent.g, Theme.accent.b, 0.07)
         : dropTarget ? Qt.rgba(Theme.accent.r, Theme.accent.g, Theme.accent.b, 0.20)
         : r.current ? Qt.rgba(Theme.accent.r, Theme.accent.g, Theme.accent.b, hot ? 0.15 : 0.10)
         : hot ? Theme.hover : "transparent"
    Behavior on color { ColorAnimation { duration: Theme.motionFast } }
    border.width: r.placeholder || dropTarget || focused ? 1 : 0
    border.color: r.placeholder ? Qt.rgba(Theme.accent.r, Theme.accent.g, Theme.accent.b, 0.45)
                : Qt.rgba(Theme.accent.r, Theme.accent.g, Theme.accent.b, dropTarget ? 0.9 : 0.7)

    // Renaming the folder's name in the sidebar (the folder on disk keeps its name).
    property bool renaming: false
    onRenamingChanged: if (renaming) { headEditor.text = r.alias || r.name; headEditor.forceActiveFocus(); headEditor.selectAll() }
    function beginRename() { renaming = true }
    function commitRename() {
        if (!renaming) return
        renaming = false
        const name = headEditor.text.trim()
        ipc.renameProject(r.path, name === r.folderName ? "" : name)
    }
    function toggleCollapsed() { if (host) host.toggleFolder(r.path) }

    // Made the first time it opens (see SessionRow).
    property Popover menu: null
    function openMenu(atX, atY) {
        if (menu === null) menu = menuComponent.createObject(head)
        if (atX === undefined) {
            menu.x = head.width - menu.width - 4
            menu.y = head.height + 2
        } else {
            menu.x = Math.min(atX, head.width - 40)
            menu.y = atY + 2
        }
        menu.open()
    }

    HoverHandler { id: headHover }

    // Left accent bar on the folder you are in
    Rectangle {
        visible: head.r.current && !head.r.placeholder
        anchors.left: parent.left
        anchors.verticalCenter: parent.verticalCenter
        width: 3
        height: 16
        radius: 1.5
        color: Theme.accent
    }

    RowLayout {
        anchors.fill: parent
        anchors.leftMargin: 6
        anchors.rightMargin: 4
        spacing: 6
        visible: !head.r.placeholder && !head.renaming
        // The arrow folds the folder; the rest of the row switches to it.
        Item {
            Layout.preferredWidth: 18
            Layout.preferredHeight: 26
            Rectangle {
                anchors.centerIn: parent
                width: 20
                height: 20
                radius: 5
                color: foldArea.containsMouse ? Theme.active : "transparent"
            }
            Icon {
                anchors.centerIn: parent
                name: "chevron-right"
                size: 13
                color: foldArea.containsMouse ? Theme.text : Theme.textDim
                rotation: head.r.collapsed ? 0 : 90
                Behavior on rotation { NumberAnimation { duration: Theme.motionFast; easing.type: Theme.easeOut } }
            }
            MouseArea {
                id: foldArea
                anchors.fill: parent
                anchors.margins: -3
                enabled: !head.busy
                hoverEnabled: true
                cursorShape: Qt.PointingHandCursor
                onClicked: head.toggleCollapsed()
                ToolTip.visible: containsMouse
                ToolTip.delay: 500
                ToolTip.text: head.r.collapsed ? head.tr("ExpandProject", "Show chats") : head.tr("CollapseProject", "Hide chats")
            }
        }
        Icon {
            name: !head.r.exists ? "alert-triangle" : (head.r.pinned ? "pin" : "folder")
            size: head.r.pinned && head.r.exists ? 14 : 16
            Layout.preferredWidth: 16
            color: !head.r.exists ? Theme.warning
                 : head.dropTarget || head.r.current ? Theme.accentSecondary
                 : head.r.pinned ? Theme.accentSecondary : Theme.textSecondary
        }
        Text {
            id: nameText
            Layout.fillWidth: true
            Layout.leftMargin: 2
            text: head.r.name || ""
            elide: Text.ElideRight
            color: !head.r.exists ? Theme.textDim : (head.r.current || head.hot || head.dropTarget ? Theme.text : Theme.textSecondary)
            font.family: Theme.sans
            font.pixelSize: 14
            font.weight: head.r.current ? Font.DemiBold : Font.Medium
        }
        // Dropping a chat here moves it: say so.
        Text {
            visible: head.dropTarget
            text: head.tr("MoveHere", "Move here")
            color: Theme.accentSecondary
            font.family: Theme.sans
            font.pixelSize: 12
            font.weight: Font.DemiBold
        }
        // The folder is gone
        Rectangle {
            visible: !head.r.exists && !head.hot && !head.dropTarget
            implicitWidth: missingText.implicitWidth + 12
            implicitHeight: 18
            radius: 9
            color: Theme.warningSoft
            Text {
                id: missingText
                anchors.centerIn: parent
                text: head.tr("FolderMissingTag", "Missing")
                color: Theme.warning
                font.family: Theme.sans
                font.pixelSize: 11
                font.weight: Font.DemiBold
            }
        }
        // Chats of this folder working right now (amber when one waits for you)
        Rectangle {
            visible: head.r.running > 0 && !head.hot && !head.dropTarget
            implicitWidth: liveRow.implicitWidth + 12
            implicitHeight: 18
            radius: 9
            color: head.r.waiting ? Theme.warningSoft : Theme.accentSoft
            Row {
                id: liveRow
                anchors.centerIn: parent
                spacing: 4
                Icon {
                    id: headSpin
                    anchors.verticalCenter: parent.verticalCenter
                    name: head.r.waiting ? "alert-circle" : "loader"
                    size: 11
                    color: head.r.waiting ? Theme.warning : Theme.accentSecondary
                    RotationAnimator on rotation { running: headSpin.visible && !head.r.waiting; from: 0; to: 360; duration: 1000; loops: Animation.Infinite }
                }
                Text {
                    anchors.verticalCenter: parent.verticalCenter
                    text: head.r.running || 0
                    color: head.r.waiting ? Theme.warning : Theme.accentSecondary
                    font.family: Theme.sans
                    font.pixelSize: 11
                    font.weight: Font.DemiBold
                }
            }
            ToolTip.visible: liveHover.hovered
            ToolTip.delay: 300
            ToolTip.text: head.r.waiting ? head.tr("FolderWaiting", "A chat here is waiting for you")
                                         : head.tr("FolderRunning", "{n} working", { n: head.r.running })
            HoverHandler { id: liveHover }
        }
        // A folded folder still says it has replies you have not read.
        Rectangle {
            visible: head.r.collapsed && (head.r.unread || 0) > 0 && (head.r.running || 0) === 0 && !head.hot && !head.dropTarget
            implicitWidth: 7
            implicitHeight: 7
            radius: 3.5
            color: Theme.accent
        }
        Text {
            visible: !head.hot && !head.dropTarget && head.r.exists && (head.r.count || 0) > 0 && (head.r.running || 0) === 0
            text: head.r.count || 0
            color: Theme.textDim
            font.family: Theme.sans
            font.pixelSize: 12
            font.features: { "tnum": 1 }
            Layout.rightMargin: 6
        }
        IconButton {
            visible: !head.r.exists && head.hot
            icon: "refresh-cw"
            iconSize: 14
            implicitWidth: 26
            implicitHeight: 26
            tip: head.tr("CheckAgain", "Check again")
            onClicked: ipc.checkProjects(true)
        }
        IconButton {
            visible: head.r.exists && head.hot
            icon: "plus"
            iconSize: 16
            implicitWidth: 26
            implicitHeight: 26
            tip: head.tr("NewChatHere", "New chat in this project")
            onClicked: head.host.newChatInRequested(head.r.path)
        }
        IconButton {
            id: headMenuButton
            visible: head.hot
            icon: "more-horizontal"
            iconSize: 16
            implicitWidth: 26
            implicitHeight: 26
            active: head.menuOpen
            tip: head.tr("FolderMenu", "More")
            onClicked: head.menuOpen ? head.menu.close() : head.openMenu()
        }
    }

    TextField {
        id: headEditor
        visible: head.renaming
        anchors.fill: parent
        anchors.margins: 2
        anchors.leftMargin: 28
        color: Theme.text
        selectionColor: Theme.accent
        font.family: Theme.sans
        font.pixelSize: 14
        maximumLength: 60
        leftPadding: 8
        placeholderText: head.r.folderName || ""
        background: Rectangle { radius: 6; color: Theme.input; border.width: 1; border.color: Theme.accent }
        onAccepted: head.commitRename()
        onActiveFocusChanged: if (!activeFocus) head.commitRename()
        Keys.onEscapePressed: head.renaming = false
    }

    MouseArea {
        id: headArea
        anchors.fill: parent
        z: -1
        // Stays enabled while this row is the drag placeholder: it holds the drag's grab.
        hoverEnabled: true
        acceptedButtons: Qt.LeftButton | Qt.RightButton
        cursorShape: head.busy ? Qt.ClosedHandCursor : Qt.PointingHandCursor
        preventStealing: dragging
        property point pressedAt
        property bool dragging: false
        property bool armed: false
        onPressed: (mouse) => {
            if (mouse.button === Qt.RightButton) {
                head.openMenu(mouse.x, mouse.y)
                return
            }
            pressedAt = Qt.point(mouse.x, mouse.y)
            armed = head.host !== null && head.host.canReorder && !head.renaming
            dragging = false
        }
        onPositionChanged: (mouse) => {
            if (!armed || !(mouse.buttons & Qt.LeftButton)) return
            const p = mapToItem(head.host, mouse.x, mouse.y)
            if (!dragging) {
                if (Math.abs(mouse.y - pressedAt.y) + Math.abs(mouse.x - pressedAt.x) < 6) return
                dragging = true
                head.host.beginFolderDrag(head.r, p, pressedAt.y)
            }
            head.host.moveDrag(p)
        }
        onReleased: {
            if (dragging) {
                head.host.endDrag(true)
                Qt.callLater(function () { headArea.dragging = false })
            }
            armed = false
        }
        onCanceled: {
            if (dragging) head.host.endDrag(false)
            dragging = false
            armed = false
        }
        // Switch to this folder: a fresh chat there, with its chats shown.
        onClicked: (mouse) => {
            if (dragging || mouse.button !== Qt.LeftButton) return
            if (head.host) head.host.cursorTo("project:" + head.r.path)
            if (head.r.collapsed) head.toggleCollapsed()
            if (!head.r.exists) {
                // Maybe it is back (a share that reconnected); either way, show the options.
                ipc.checkProjects(false)
                head.openMenu()
            } else if (!head.r.current) {
                head.host.newChatInRequested(head.r.path)
            }
        }
        ToolTip.visible: containsMouse && !head.busy && !pressed && !head.menuOpen
        ToolTip.delay: 700
        ToolTip.text: (head.r.path || "").replace(/^\\\\\?\\/, "")
                      + (!head.r.exists ? "\n" + head.tr("FolderNotFoundTip", "Folder not found. Click to locate it or check again.")
                         : head.r.current ? "\n" + head.tr("CurrentProject", "You are working in this project")
                         : "\n" + head.tr("SwitchProject", "Click to switch to this project"))
                      + (head.host && head.host.canReorder ? "\n" + head.tr("DragToReorder", "Drag to reorder") : "")
    }

    Component {
        id: menuComponent
        Popover {
            id: popup
            parent: head
            width: head.r.exists ? 236 : 276
            contentItem: ColumnLayout {
                spacing: 0
                // The folder is gone: say which, and how to get it back.
                ColumnLayout {
                    visible: !head.r.exists
                    Layout.fillWidth: true
                    Layout.margins: 8
                    Layout.bottomMargin: 6
                    spacing: 3
                    Text {
                        Layout.fillWidth: true
                        text: head.tr("FolderNotFound", "Folder not found")
                        color: Theme.warning
                        font.family: Theme.sans
                        font.pixelSize: 13
                        font.weight: Font.DemiBold
                    }
                    Text {
                        Layout.fillWidth: true
                        text: (head.r.path || "").replace(/^\\\\\?\\/, "")
                        wrapMode: Text.WrapAnywhere
                        maximumLineCount: 3
                        elide: Text.ElideMiddle
                        color: Theme.textDim
                        font.family: Theme.mono
                        font.pixelSize: 11
                    }
                }
                MenuRow {
                    visible: !head.r.exists
                    icon: "folder"
                    label: head.tr("LocateFolder", "Locate folder…")
                    onTriggered: { popup.close(); ipc.requestPanel("locate:" + head.r.path) }
                }
                MenuRow {
                    visible: !head.r.exists
                    icon: "refresh-cw"
                    label: head.tr("CheckAgain", "Check again")
                    onTriggered: { popup.close(); ipc.checkProjects(true) }
                }
                MenuRow {
                    visible: head.r.exists
                    icon: "plus"
                    label: head.tr("NewChatHere", "New chat in this project")
                    onTriggered: { popup.close(); head.host.newChatInRequested(head.r.path) }
                }
                MenuRow {
                    visible: head.r.exists
                    icon: "folder"
                    label: head.tr("RevealFolder", "Show in file explorer")
                    onTriggered: { popup.close(); Qt.openUrlExternally("file:///" + head.r.path.replace(/\\/g, "/")) }
                }
                MenuDivider {}
                MenuRow {
                    icon: "pin"
                    label: head.r.pinned ? head.tr("UnpinProject", "Unpin from top") : head.tr("PinProject", "Pin to top")
                    onTriggered: { popup.close(); ipc.pinProject(head.r.path, !head.r.pinned) }
                }
                MenuRow {
                    icon: "arrow-up"
                    label: head.tr("MoveUp", "Move up")
                    kbd: "Ctrl ↑"
                    enabledRow: head.host !== null && popup.opened && head.host.canStepFolder(head.r.path, -1)
                    onTriggered: { popup.close(); head.host.stepFolder(head.r.path, -1) }
                }
                MenuRow {
                    icon: "arrow-down"
                    label: head.tr("MoveDown", "Move down")
                    kbd: "Ctrl ↓"
                    enabledRow: head.host !== null && popup.opened && head.host.canStepFolder(head.r.path, 1)
                    onTriggered: { popup.close(); head.host.stepFolder(head.r.path, 1) }
                }
                MenuRow {
                    icon: "type"
                    label: head.tr("RenameProject", "Rename in sidebar…")
                    kbd: "F2"
                    onTriggered: { popup.close(); head.beginRename() }
                }
                MenuRow {
                    icon: head.r.collapsed ? "maximize-2" : "minimize-2"
                    label: head.r.collapsed ? head.tr("ExpandProject", "Show chats") : head.tr("CollapseProject", "Hide chats")
                    onTriggered: { popup.close(); head.toggleCollapsed() }
                }
                MenuRow {
                    visible: head.r.exists
                    icon: "sliders"
                    label: head.tr("ProjectSettings", "Project settings")
                    onTriggered: { popup.close(); head.host.showProjectSettings(head.r) }
                }
                MenuRow {
                    icon: "copy"
                    label: head.tr("CopyPath", "Copy path")
                    onTriggered: { popup.close(); ipc.copyText(head.r.path) }
                }
                MenuDivider { visible: !head.r.scratch || head.r.total > 0 }
                // Chats stay; the folder leaves the list until you open it again.
                MenuRow {
                    visible: !head.r.scratch
                    icon: "folder-minus"
                    label: head.tr("RemoveProject", "Remove from list")
                    onTriggered: {
                        popup.close()
                        if (head.r.current) ipc.newChat()
                        ipc.removeProject(head.r.path)
                    }
                }
                // Deletes the chats too (files on disk are never touched). Asks twice.
                MenuRow {
                    id: deleteRow
                    visible: !head.r.scratch || head.r.total > 0
                    property bool armed: false
                    icon: "trash-2"
                    danger: true
                    label: armed ? head.tr("DeleteProjectConfirm", "Click again to delete {n} chats").replace("{n}", head.r.total)
                                 : (head.r.scratch ? head.tr("DeleteScratchChats", "Delete these chats")
                                                   : head.tr("DeleteProject", "Remove and delete its chats"))
                    onTriggered: {
                        if (!armed && head.r.total > 0) { armed = true; disarm.restart(); return }
                        armed = false
                        popup.close()
                        if (head.r.current) ipc.newChat()
                        ipc.deleteProject(head.r.path)
                    }
                    Timer { id: disarm; interval: 4000; onTriggered: deleteRow.armed = false }
                }
            }
        }
    }
}
