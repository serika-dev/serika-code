import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

// Projects (folders) with their chats, search and filters, plan usage, and the account card.
//
// Folders: drag one up or down to reorder (into the Pinned group to pin it, out to unpin it),
// or Move up / Move down in its menu (Ctrl+↑/↓). Drag a chat onto a folder to move it there.
// Keyboard, once the list has focus (Tab or ↓ from the search): ↑/↓ move, Enter opens,
// ←/→ fold, E settles, F2 renames, Delete deletes (Undo brings it back), Menu opens the menu.
Rectangle {
    id: side
    property bool open: true

    // Folders come and go (a network share, an unplugged drive): look again while one is
    // missing, and whenever you come back to the app.
    readonly property bool anyMissing: ipc.projects.some(function (p) { return !p.exists })
    Timer {
        interval: 20000
        repeat: true
        running: side.anyMissing && Qt.application.state === Qt.ApplicationActive
        onTriggered: ipc.checkProjects(false)
    }
    Connections {
        target: Qt.application
        function onStateChanged() { if (Qt.application.state === Qt.ApplicationActive) ipc.checkProjects(false) }
    }
    property var expanded: ({})
    readonly property int chatLimit: 6
    signal toggleRequested()
    signal settingsRequested(string tab)
    signal addProjectRequested()
    signal newChatRequested()
    signal newChatInRequested(string path)

    readonly property var dict: ipc.strings
    function t(key, values) { return Format.t(dict, key, values) }
    function tr(key, fallback, values) { return Format.tr(dict, key, fallback, values) }

    // How the chat list is arranged, kept in ui.json: grouped by project, by day, or one list;
    // sorted by last activity, newest first, or name; running chats optionally on top.
    readonly property string groupBy: ["projects", "date", "none"].indexOf(ipc.ui.sidebarGroup) >= 0 ? ipc.ui.sidebarGroup : "projects"
    readonly property string sortBy: ["recent", "created", "title"].indexOf(ipc.ui.sidebarSort) >= 0 ? ipc.ui.sidebarSort : "recent"
    readonly property bool runningFirst: ipc.ui.sidebarRunningFirst !== false
    // Folded folders and day groups, kept in ui.json so they stay folded after a restart.
    readonly property var collapsed: {
        const saved = ipc.ui.sidebarCollapsed
        return saved && typeof saved === "object" ? saved : ({})
    }
    function setCollapsed(next) { ipc.setUi("sidebarCollapsed", next) }
    function flip(map, path) {
        const next = Object.assign({}, map)
        next[path] = !(map[path] === true)
        return next
    }
    function toggleFolder(path) { setCollapsed(flip(collapsed, path)) }
    // Quick filter under the search: all, unread, running or pinned chats.
    property string filterMode: "all"
    readonly property string query: filter.text.trim()
    readonly property string activeId: ipc.activeSession.length > 0 ? ipc.activeSession : ipc.currentDraft

    // Chats plus new chats that have no message yet (drafts), which show at once.
    readonly property var allChats: {
        const keyOf = function (path) {
            for (let i = 0; i < ipc.projects.length; i++)
                if (ipc.projects[i].path === path) return ipc.projects[i].key
            return (path || "").replace(/\\/g, "/").toLowerCase()
        }
        const fresh = ipc.drafts.filter(function (d) { return d.fresh }).map(function (d) {
            const firstLine = (d.text || "").trim().split("\n")[0]
            return { id: d.id, title: firstLine.length > 0 ? firstLine : "", updatedAt: d.updatedAt, createdAt: d.createdAt,
                     project: d.project, key: keyOf(d.project), draft: true }
        })
        return fresh.concat(ipc.sessions)
    }
    readonly property var draftIds: {
        const map = {}
        ipc.drafts.forEach(function (d) { if ((d.text || "").trim().length > 0) map[d.id] = true })
        return map
    }
    readonly property var counts: Format.filterCounts(allChats, ipc.liveChats)
    // Ticks once a minute so a snoozed thread comes back when its time is up.
    property int minute: 0
    Timer { interval: 60000; running: true; repeat: true; onTriggered: side.minute++ }
    readonly property var rows: {
        side.minute
        const opts = { filter: side.filterMode, keepId: side.activeId,
                       drag: side.dragKind === "folder" ? { order: side.dragOrder, path: side.dragPath } : null }
        return groupBy === "projects"
            ? Format.projectRows(ipc.projects, allChats, filter.text, collapsed, expanded, chatLimit, ipc.liveChats, sortBy, runningFirst, ipc.searchHits, opts)
            : Format.chatRows(allChats, filter.text, collapsed, ipc.liveChats, groupBy, sortBy, runningFirst, ipc.searchHits, opts)
    }
    readonly property bool anyExpanded: rows.some(function (r) { return (r.kind === "project" || r.kind === "group") && !r.collapsed })

    // Rows live in a ListModel patched in place (moved, inserted, updated, removed), so rows
    // slide instead of the list being rebuilt. The key and JSON of each row are mirrored here:
    // asking the model for them costs far more with hundreds of chats.
    ListModel { id: rowModel }
    property var modelKeys: []
    property var modelJson: []
    function rowKey(r) { return r.kind + ":" + (r.id || r.key || r.path || "") }
    function syncRows() {
        const list = side.rows
        const keys = side.modelKeys
        const jsons = side.modelJson
        const wanted = {}
        for (let i = 0; i < list.length; i++) wanted[rowKey(list[i])] = true
        // Rows that left fade out where they are; the rest close the gap.
        for (let i = keys.length - 1; i >= 0; i--) {
            if (wanted[keys[i]]) continue
            rowModel.remove(i)
            keys.splice(i, 1)
            jsons.splice(i, 1)
        }
        for (let i = 0; i < list.length; i++) {
            const key = rowKey(list[i])
            const json = JSON.stringify(list[i])
            if (i < keys.length && keys[i] !== key) {
                const found = keys.indexOf(key, i + 1)
                if (found >= 0) {
                    rowModel.move(found, i, 1)
                    keys.splice(i, 0, keys.splice(found, 1)[0])
                    jsons.splice(i, 0, jsons.splice(found, 1)[0])
                } else {
                    rowModel.insert(i, { key: key, json: json })
                    keys.splice(i, 0, key)
                    jsons.splice(i, 0, json)
                }
            }
            if (i < keys.length) {
                if (jsons[i] !== json) {
                    rowModel.setProperty(i, "json", json)
                    jsons[i] = json
                }
            } else {
                rowModel.append({ key: key, json: json })
                keys.push(key)
                jsons.push(json)
            }
        }
    }
    onRowsChanged: syncRows()
    Component.onCompleted: syncRows()

    function openAccount() { accountMenu.open() }
    function focusSearch() { filter.forceActiveFocus() }
    // Chats in the order the sidebar shows them, for keyboard switching.
    function chatIds() {
        return side.rows.filter(function (r) { return r.kind === "session" }).map(function (r) { return r.id })
    }
    function openNth(n) {
        const ids = chatIds()
        if (n < ids.length) ipc.openSession(ids[n])
    }
    function step(delta) {
        const ids = chatIds()
        if (ids.length === 0) return
        const at = ids.indexOf(side.activeId)
        ipc.openSession(ids[(at < 0 ? 0 : at + delta + ids.length) % ids.length])
    }
    function showProjectSettings(r) { projectSettings.show(r) }
    // Settings of the project you are in (the first project row otherwise).
    function openProjectSettings() {
        const heads = side.rows.filter(function (r) { return r.kind === "project" })
        const row = heads.filter(function (r) { return r.current })[0] || heads[0]
        if (row) projectSettings.show(row)
    }
    function collapseAll() {
        const next = {}
        side.rows.forEach(function (r) {
            if (r.kind === "project") next[r.path] = true
            if (r.kind === "group") next["group:" + r.key] = true
        })
        setCollapsed(next)
    }
    function expandAll() { setCollapsed({}) }

    // ---- Folder order ----

    // Folders can be arranged by hand while they are grouped by project and nothing narrows
    // the list (a search or a filter hides some of them).
    readonly property bool canReorder: groupBy === "projects" && query.length === 0 && filterMode === "all"
    function folderList() {
        return side.rows.filter(function (r) { return r.kind === "project" }).map(function (r) { return { path: r.path, pinned: r.pinned === true } })
    }
    function saveFolders(folders) {
        ipc.reorderProjects(folders.map(function (f) { return f.path }),
                            folders.filter(function (f) { return f.pinned }).map(function (f) { return f.path }))
    }
    function canStepFolder(path, delta) { return canReorder && Format.folderStep(folderList(), path, delta) !== null }
    function stepFolder(path, delta) {
        if (!canReorder) return
        const next = Format.folderStep(folderList(), path, delta)
        if (next) saveFolders(next)
    }

    // ---- Dragging (a folder to reorder it, a chat onto a folder to move it) ----

    readonly property int rowHeight: 34
    readonly property int sectionHeight: 28
    property string dragKind: ""          // "folder" or "chat"
    property point dragPoint               // pointer, in sidebar coordinates
    property real grabY: 0                 // where the folder row was grabbed
    property string dragPath: ""           // folder being dragged
    property var dragRow: ({})
    property var dragOrder: []
    property var dragStartOrder: []
    property string dragChat: ""           // chat being dragged
    property string dragTitle: ""
    property string dragFrom: ""           // its folder
    property string dropPath: ""           // folder the chat would move to

    property real dragShift: 0             // pointer row vs. placeholder, when the list cannot scroll to line them up
    readonly property var dragMetrics: ({ rowH: rowHeight, sectionH: sectionHeight, spacing: list.spacing })
    function firstRowTop() {
        const first = list.itemAtIndex(0)
        return first ? first.y : list.originY
    }
    function beginFolderDrag(r, point, grabOffset) {
        if (!canReorder || dragKind !== "") return
        dragStartOrder = folderList()
        dragOrder = dragStartOrder
        dragRow = r
        dragPath = r.path
        grabY = grabOffset
        dragPoint = point
        dragShift = 0
        // The list folds to folder rows only. Scroll it so the dragged folder's slot sits
        // under the pointer; whatever is left over is remembered, so the folder does not move
        // until the pointer does.
        ghostSettle.restart()
        dragKind = "folder"
        list.forceLayout()
        const slotTop = firstRowTop() + Format.folderSlotTop(dragOrder, dragPath, dragMetrics)
        const pointerTop = function () { return list.contentItem.mapFromItem(side, point.x, point.y).y - grabY }
        const top = list.originY
        const bottom = Math.max(top, list.originY + list.contentHeight - list.height)
        list.contentY = Math.max(top, Math.min(bottom, list.contentY - (pointerTop() - slotTop)))
        dragShift = pointerTop() - slotTop
    }
    function beginChatDrag(id, title, from, point) {
        if (groupBy !== "projects" || dragKind !== "") return
        dragChat = id
        dragTitle = title
        dragFrom = from
        dropPath = ""
        dragPoint = point
        dragKind = "chat"
    }
    // The folder a row belongs to, if a chat can be moved there.
    function folderAt(contentY) {
        const cell = list.itemAt(list.width / 2, contentY)
        if (!cell || !cell.folderPath) return ""
        const head = side.rows.filter(function (r) { return r.kind === "project" && r.path === cell.folderPath })[0]
        return head && head.exists ? head.path : ""
    }
    function moveDrag(point) {
        if (dragKind === "") return
        dragPoint = point
        const inList = list.contentItem.mapFromItem(side, point.x, point.y)
        if (dragKind === "folder") {
            const centre = inList.y - dragShift - firstRowTop() - grabY + rowHeight / 2
            const result = Format.folderDrop(dragOrder, dragPath, centre, dragMetrics)
            if (result && !Format.sameFolders(result.folders, dragOrder)) dragOrder = result.folders
        } else {
            const local = list.mapFromItem(side, point.x, point.y)
            const over = local.y >= 0 && local.y <= list.height && local.x >= -8 && local.x <= list.width + 8
            const path = over ? folderAt(inList.y) : ""
            dropPath = path.length > 0 && !Format.samePath(path, dragFrom) ? path : ""
        }
    }
    function endDrag(commit) {
        if (dragKind === "folder") {
            if (commit && !Format.sameFolders(dragOrder, dragStartOrder)) saveFolders(dragOrder)
            cursor = "project:" + dragPath
            const dropped = dragPath
            dragKind = ""
            dragPath = ""
            // The chats unfold again; keep the folder you moved in view.
            list.forceLayout()
            const at = folderRowIndex(dropped)
            if (at >= 0) list.positionViewAtIndex(at, ListView.Contain)
            return
        } else if (dragKind === "chat") {
            if (commit && dropPath.length > 0) {
                const target = dropPath
                ipc.moveSession(dragChat, target)
                // Show it where it went.
                if (collapsed[target] === true) setCollapsed(flip(collapsed, target))
                cursor = "session:" + dragChat
            }
        }
        dragKind = ""
        dragPath = ""
        dragChat = ""
        dropPath = ""
    }
    Shortcut { sequence: "Escape"; enabled: side.dragKind !== ""; onActivated: side.endDrag(false) }
    // Near the top or bottom edge the list scrolls under the dragged row.
    Timer {
        interval: 16
        repeat: true
        running: side.dragKind !== ""
        onTriggered: {
            const local = list.mapFromItem(side, side.dragPoint.x, side.dragPoint.y)
            const edge = 40
            let speed = 0
            if (local.y < edge) speed = -Math.min(18, Math.ceil((edge - local.y) / 3))
            else if (local.y > list.height - edge) speed = Math.min(18, Math.ceil((local.y - list.height + edge) / 3))
            if (speed === 0) return
            const top = list.originY
            const bottom = Math.max(top, list.originY + list.contentHeight - list.height)
            const next = Math.max(top, Math.min(bottom, list.contentY + speed))
            if (next !== list.contentY) {
                list.contentY = next
                side.moveDrag(side.dragPoint)
            }
        }
    }

    // ---- Keyboard ----

    property string cursor: ""             // key of the row the keyboard is on
    function cursorTo(key) { cursor = key }
    function cursorIndex() { return side.modelKeys.indexOf(cursor) }
    function placeCursor(index) {
        if (index < 0 || index >= side.rows.length) return
        cursor = rowKey(side.rows[index])
        list.positionViewAtIndex(index, ListView.Contain)
    }
    function cursorItem() {
        const cell = list.itemAtIndex(cursorIndex())
        return cell ? cell.content : null
    }
    function enterList() {
        list.forceActiveFocus()
        if (cursorIndex() < 0) {
            const at = side.modelKeys.indexOf("session:" + side.activeId)
            placeCursor(at >= 0 ? at : Format.stepRow(side.rows, -1, 1))
        }
    }
    function activate(r) {
        if (!r) return
        if (r.kind === "session") ipc.openSession(r.id)
        else if (r.kind === "project") {
            if (r.collapsed) toggleFolder(r.path)
            if (!r.exists) { const item = cursorItem(); if (item) item.openMenu() }
            else if (!r.current) newChatInRequested(r.path)
        }
        else if (r.kind === "group") toggleGroup(r)
        else if (r.kind === "more") expanded = flip(expanded, r.path)
        else if (r.kind === "shelf") expanded = flip(expanded, r.shelf + ":" + r.path)
        else if (r.kind === "missing") ipc.requestPanel("locate:" + r.path)
    }
    function toggleGroup(r) {
        // Settled / Snoozed groups start closed, so set the state outright.
        if (r.shelf) {
            const next = Object.assign({}, collapsed)
            next["group:" + r.key] = !r.collapsed
            setCollapsed(next)
        } else {
            setCollapsed(flip(collapsed, "group:" + r.key))
        }
    }
    function folderRowIndex(path) { return side.modelKeys.indexOf("project:" + path) }
    function handleKey(event) {
        const rows = side.rows
        if (rows.length === 0) return
        let index = cursorIndex()
        const r = index >= 0 ? rows[index] : null
        const ctrl = (event.modifiers & Qt.ControlModifier) !== 0
        switch (event.key) {
        case Qt.Key_Down:
        case Qt.Key_Up: {
            const delta = event.key === Qt.Key_Down ? 1 : -1
            if (ctrl) {
                if (r && r.kind === "project") stepFolder(r.path, delta)
            } else {
                placeCursor(Format.stepRow(rows, index < 0 ? (delta > 0 ? -1 : rows.length) : index, delta))
            }
            break
        }
        case Qt.Key_Home: placeCursor(Format.stepRow(rows, -1, 1)); break
        case Qt.Key_End: placeCursor(Format.stepRow(rows, rows.length, -1)); break
        case Qt.Key_PageDown: placeCursor(Format.stepRow(rows, Math.min(rows.length - 1, index + 9), -1)); break
        case Qt.Key_PageUp: placeCursor(Format.stepRow(rows, Math.max(0, index - 9), 1)); break
        case Qt.Key_Return:
        case Qt.Key_Enter:
        case Qt.Key_Space:
            activate(r)
            break
        case Qt.Key_Left:
            if (!r) break
            if ((r.kind === "project" || r.kind === "group") && !r.collapsed) {
                if (r.kind === "project") toggleFolder(r.path)
                else toggleGroup(r)
            } else if (r.kind !== "project" && r.kind !== "group" && groupBy === "projects") {
                const head = folderRowIndex(r.project || r.path)
                if (head >= 0) placeCursor(head)
            }
            break
        case Qt.Key_Right:
            if (r && r.kind === "project" && r.collapsed) toggleFolder(r.path)
            else if (r && r.kind === "group" && r.collapsed) toggleGroup(r)
            break
        case Qt.Key_E:
            if (r && r.kind === "session" && !ctrl) { const item = cursorItem(); if (item) item.toggleSettled() }
            else return
            break
        case Qt.Key_F2: {
            const item = cursorItem()
            if (item && r.kind === "session") item.beginEdit()
            else if (item && r.kind === "project") item.beginRename()
            break
        }
        case Qt.Key_Delete:
            if (r && r.kind === "session") {
                // The next row takes the cursor; the toast can bring the chat back.
                const next = Format.stepRow(rows, index, 1)
                const fallback = Format.stepRow(rows, index, -1)
                cursor = rowKey(rows[next !== index ? next : fallback])
                ipc.deleteSession(r.id)
            }
            break
        case Qt.Key_Menu:
        case Qt.Key_F10: {
            if (event.key === Qt.Key_F10 && !(event.modifiers & Qt.ShiftModifier)) return
            const item = cursorItem()
            if (item && item.openMenu) item.openMenu()
            break
        }
        case Qt.Key_Escape:
            if (filter.text.length > 0 || filterMode !== "all") { filter.text = ""; filterMode = "all" }
            else filter.forceActiveFocus()
            break
        default:
            return
        }
        event.accepted = true
    }

    // Width when open; the shell lets you drag the edge and remembers it.
    property real expandedWidth: 272
    property bool resizing: false
    width: open ? expandedWidth : 56
    color: Theme.card
    clip: true
    Behavior on width { enabled: !side.resizing; NumberAnimation { duration: Theme.motionBase; easing.type: Theme.easeEmphasis } }

    Rectangle { anchors.right: parent.right; width: 1; height: parent.height; color: Theme.borderSubtle }

    component NavRow: Rectangle {
        id: nav
        property string icon: "edit"
        property string label: ""
        property var keys: []
        signal triggered()
        Layout.fillWidth: true
        implicitHeight: 36
        radius: 8
        color: navArea.containsMouse ? Theme.hover : "transparent"
        Behavior on color { ColorAnimation { duration: Theme.motionFast } }
        RowLayout {
            anchors.fill: parent
            anchors.leftMargin: 10
            anchors.rightMargin: 10
            spacing: 12
            Icon { name: nav.icon; size: 18; color: navArea.containsMouse ? Theme.text : Theme.textSecondary }
            Text {
                Layout.fillWidth: true
                text: nav.label
                elide: Text.ElideRight
                color: Theme.text
                font.family: Theme.sans
                font.pixelSize: 14
            }
            Repeater {
                model: nav.keys
                delegate: Kbd { required property string modelData; label: modelData }
            }
        }
        MouseArea {
            id: navArea
            anchors.fill: parent
            hoverEnabled: true
            cursorShape: Qt.PointingHandCursor
            onClicked: nav.triggered()
        }
    }

    ProjectSettingsSheet { id: projectSettings }

    // Rows of the group-and-sort menu: the chosen one shows a check instead of its icon.
    component Choice: MenuRow {
        property bool chosen: false
        property string glyph: ""
        icon: chosen ? "check" : glyph
    }
    component Heading: Text {
        Layout.leftMargin: 10
        Layout.topMargin: 6
        Layout.bottomMargin: 2
        color: Theme.textDim
        font.family: Theme.sans
        font.pixelSize: 11
        font.weight: Font.Medium
        font.capitalization: Font.AllUppercase
        font.letterSpacing: 0.6
    }
    // A filter chip under the search: label, count, chosen or not. Tab reaches them; ←/→ move
    // between them, Space or Enter picks one, ↓ goes into the list.
    component Chip: Rectangle {
        id: chip
        property string mode: "all"
        property string label: ""
        property int count: 0
        property bool showCount: count > 0
        readonly property bool chosen: side.filterMode === mode
        Layout.fillWidth: false
        Layout.preferredHeight: 26
        implicitWidth: chipRow.implicitWidth + 16
        radius: 13
        activeFocusOnTab: true
        color: chosen ? Theme.accentSoft : (chipArea.containsMouse ? Theme.hover : "transparent")
        border.width: activeFocus ? 1 : (chosen ? 0 : 1)
        border.color: activeFocus ? Theme.accent : Theme.borderSubtle
        Behavior on color { ColorAnimation { duration: Theme.motionFast } }
        function pick() { side.filterMode = (chosen && mode !== "all") ? "all" : mode }
        Row {
            id: chipRow
            anchors.centerIn: parent
            spacing: 5
            Text {
                anchors.verticalCenter: parent.verticalCenter
                text: chip.label
                color: chip.chosen ? Theme.accentSecondary : (chipArea.containsMouse ? Theme.text : Theme.textSecondary)
                font.family: Theme.sans
                font.pixelSize: 12
                font.weight: chip.chosen ? Font.DemiBold : Font.Medium
            }
            Text {
                visible: chip.showCount
                anchors.verticalCenter: parent.verticalCenter
                text: chip.count > 99 ? "99+" : chip.count
                color: chip.chosen ? Theme.accentSecondary : Theme.textDim
                font.family: Theme.sans
                font.pixelSize: 11
                font.weight: Font.DemiBold
                font.features: { "tnum": 1 }
            }
        }
        MouseArea {
            id: chipArea
            anchors.fill: parent
            hoverEnabled: true
            cursorShape: Qt.PointingHandCursor
            onClicked: chip.pick()
        }
        Keys.onSpacePressed: pick()
        Keys.onReturnPressed: pick()
        Keys.onEnterPressed: pick()
        Keys.onDownPressed: side.enterList()
        Keys.onLeftPressed: nextItemInFocusChain(false).forceActiveFocus()
        Keys.onRightPressed: { const next = nextItemInFocusChain(true); if (next !== list) next.forceActiveFocus() }
    }
    // A small link-like button inside a row ("Locate…", "Start a chat").
    component LinkButton: Text {
        id: link
        signal clicked()
        property color tint: Theme.accentSecondary
        color: linkArea.containsMouse ? Theme.text : tint
        font.family: Theme.sans
        font.pixelSize: 12
        font.weight: Font.Medium
        font.underline: linkArea.containsMouse
        MouseArea {
            id: linkArea
            anchors.fill: parent
            anchors.margins: -4
            hoverEnabled: true
            cursorShape: Qt.PointingHandCursor
            onClicked: link.clicked()
        }
    }

    // Expanded sidebar
    ColumnLayout {
        id: full
        anchors.fill: parent
        anchors.margins: 8
        spacing: 2
        opacity: side.width > 170 ? 1 : 0
        visible: opacity > 0
        Behavior on opacity { NumberAnimation { duration: 120 } }

        RowLayout {
            Layout.fillWidth: true
            Layout.preferredHeight: 40
            Layout.leftMargin: 10
            spacing: 0
            Text {
                text: "serika"
                color: Theme.text
                font.family: Theme.brand
                font.pixelSize: 19
                font.weight: Font.DemiBold
                font.letterSpacing: -0.4
            }
            Text {
                text: " code"
                color: Theme.textDim
                font.family: Theme.brand
                font.pixelSize: 19
                font.letterSpacing: -0.4
            }
            Item { Layout.fillWidth: true }
            IconButton {
                icon: "sidebar"
                tip: side.tr("ToggleSidebar", "Close sidebar")
                onClicked: side.toggleRequested()
            }
        }

        NavRow {
            icon: "edit"
            label: side.t("NewChat")
            keys: ["Ctrl", "N"]
            onTriggered: side.newChatRequested()
        }

        // Search
        Rectangle {
            Layout.fillWidth: true
            Layout.topMargin: 6
            Layout.preferredHeight: 36
            radius: 8
            color: Theme.hover
            border.width: 1
            border.color: filter.activeFocus ? Qt.rgba(Theme.accent.r, Theme.accent.g, Theme.accent.b, 0.6) : "transparent"
            Behavior on border.color { ColorAnimation { duration: Theme.motionFast } }
            Icon {
                anchors.left: parent.left
                anchors.leftMargin: 12
                anchors.verticalCenter: parent.verticalCenter
                name: "search"
                size: 15
                color: filter.activeFocus ? Theme.textSecondary : Theme.textDim
            }
            TextField {
                id: filter
                anchors.fill: parent
                anchors.leftMargin: 34
                anchors.rightMargin: clearSearch.visible ? 32 : 8
                placeholderText: side.t("SearchChats")
                color: Theme.text
                placeholderTextColor: Theme.textDim
                selectionColor: Theme.accent
                font.family: Theme.sans
                font.pixelSize: 14
                background: null
                verticalAlignment: TextInput.AlignVCenter
                Keys.onEscapePressed: text = ""
                Keys.onDownPressed: side.enterList()
                // Enter opens the first chat that matches.
                Keys.onReturnPressed: {
                    const first = side.rows.filter(function (r) { return r.kind === "session" })[0]
                    if (first) { ipc.openSession(first.id); side.cursor = "session:" + first.id }
                }
                // Search what was said, too: ask the agent once typing pauses.
                onTextChanged: searchPause.restart()
                Timer { id: searchPause; interval: 220; onTriggered: ipc.searchChats(filter.text) }
            }
            IconButton {
                id: clearSearch
                visible: filter.text.length > 0
                anchors.right: parent.right
                anchors.rightMargin: 4
                anchors.verticalCenter: parent.verticalCenter
                implicitWidth: 26
                implicitHeight: 26
                icon: "x"
                iconSize: 14
                tip: side.tr("ClearSearch", "Clear search")
                onClicked: { filter.text = ""; filter.forceActiveFocus() }
            }
        }

        // Quick filters
        RowLayout {
            Layout.fillWidth: true
            Layout.topMargin: 6
            spacing: 4
            // In a narrow sidebar "All" makes room: clicking the chosen chip again shows all.
            Chip { mode: "all"; label: side.tr("FilterAll", "All"); count: side.counts.all; showCount: false; visible: full.width >= 240 }
            Chip { mode: "unread"; label: side.tr("FilterUnread", "Unread"); count: side.counts.unread }
            Chip { mode: "running"; label: side.tr("FilterRunning", "Running"); count: side.counts.running }
            Chip { mode: "pinned"; label: side.tr("FilterPinned", "Pinned"); count: side.counts.pinned }
            Item { Layout.fillWidth: true }
        }

        // Projects heading
        RowLayout {
            Layout.fillWidth: true
            Layout.topMargin: 8
            Layout.leftMargin: 10
            Layout.rightMargin: 2
            spacing: 2
            Text {
                Layout.fillWidth: true
                elide: Text.ElideRight
                text: side.groupBy === "date" ? side.tr("ChatsByDate", "Chats by date")
                    : side.groupBy === "none" ? side.tr("AllChats", "All chats")
                    : side.tr("Projects", "Projects")
                color: Theme.textDim
                font.family: Theme.sans
                font.pixelSize: 12
                font.weight: Font.Medium
                font.capitalization: Font.AllUppercase
                font.letterSpacing: 0.6
            }
            IconButton {
                visible: side.rows.some(function (r) { return r.kind === "project" || r.kind === "group" })
                icon: side.anyExpanded ? "minimize-2" : "maximize-2"
                iconSize: 14
                implicitWidth: 28
                implicitHeight: 28
                tip: side.anyExpanded ? side.tr("CollapseAll", "Collapse all") : side.tr("ExpandAll", "Expand all")
                onClicked: side.anyExpanded ? side.collapseAll() : side.expandAll()
            }
            IconButton {
                id: sortButton
                icon: "sort"
                iconSize: 15
                implicitWidth: 28
                implicitHeight: 28
                active: sortMenu.opened
                tip: side.tr("SortChats", "Group and sort chats")
                onClicked: sortMenu.opened ? sortMenu.close() : sortMenu.open()
                Popover {
                    id: sortMenu
                    x: sortButton.width - width
                    y: sortButton.height + 4
                    width: 236

                    contentItem: ColumnLayout {
                        spacing: 0
                        Heading { text: side.tr("GroupBy", "Group by") }
                        Choice { glyph: "folder"; label: side.tr("GroupProjects", "Projects"); chosen: side.groupBy === "projects"; onTriggered: ipc.setUi("sidebarGroup", "projects") }
                        Choice { glyph: "calendar"; label: side.tr("GroupDate", "Date"); chosen: side.groupBy === "date"; onTriggered: ipc.setUi("sidebarGroup", "date") }
                        Choice { glyph: "list"; label: side.tr("GroupNone", "One list"); chosen: side.groupBy === "none"; onTriggered: ipc.setUi("sidebarGroup", "none") }
                        MenuDivider {}
                        Heading { text: side.tr("SortBy", "Sort by") }
                        Choice { glyph: "clock"; label: side.tr("SortRecent", "Last activity"); chosen: side.sortBy === "recent"; onTriggered: ipc.setUi("sidebarSort", "recent") }
                        Choice { glyph: "plus"; label: side.tr("SortCreated", "Newest first"); chosen: side.sortBy === "created"; onTriggered: ipc.setUi("sidebarSort", "created") }
                        Choice { glyph: "type"; label: side.tr("SortTitle", "Name, A to Z"); chosen: side.sortBy === "title"; onTriggered: ipc.setUi("sidebarSort", "title") }
                        MenuDivider {}
                        Choice {
                            glyph: "loader"
                            label: side.tr("RunningFirst", "Running chats on top")
                            chosen: side.runningFirst
                            onTriggered: ipc.setUi("sidebarRunningFirst", !side.runningFirst)
                        }
                        Choice {
                            glyph: "minimize-2"
                            label: side.tr("CollapseAll", "Collapse all")
                            onTriggered: { sortMenu.close(); side.collapseAll() }
                        }
                        Choice {
                            glyph: "maximize-2"
                            label: side.tr("ExpandAll", "Expand all")
                            onTriggered: { sortMenu.close(); side.expandAll() }
                        }
                        // Folders you arranged by hand keep that order; this hands it back to the sort.
                        Choice {
                            visible: side.groupBy === "projects" && ipc.projects.some(function (p) { return Format.hasOrder(p) })
                            glyph: "rotate-ccw"
                            label: side.tr("ResetFolderOrder", "Reset folder order")
                            onTriggered: {
                                sortMenu.close()
                                ipc.reorderProjects([], ipc.projects.filter(function (p) { return p.pinned }).map(function (p) { return p.path }))
                            }
                        }
                    }
                }
            }
            IconButton {
                icon: "folder-plus"
                iconSize: 16
                implicitWidth: 28
                implicitHeight: 28
                tip: side.tr("AddProject", "Add project folder")
                onClicked: side.addProjectRequested()
            }
        }

        ListView {
            id: list
            SmoothWheel { flickable: list }
            Layout.fillWidth: true
            Layout.fillHeight: true
            Layout.topMargin: 2
            clip: true
            spacing: 1
            activeFocusOnTab: true
            keyNavigationEnabled: false
            cacheBuffer: 600
            Keys.onPressed: (event) => side.handleKey(event)
            onActiveFocusChanged: if (activeFocus && side.cursorIndex() < 0) side.enterList()
            model: rowModel
            add: Transition {
                ParallelAnimation {
                    NumberAnimation { property: "opacity"; from: 0; to: 1; duration: Theme.motionBase; easing.type: Theme.easeOut }
                    NumberAnimation { property: "x"; from: -8; to: 0; duration: Theme.motionSlow; easing.type: Theme.easeEmphasis }
                }
            }
            remove: Transition {
                ParallelAnimation {
                    NumberAnimation { property: "opacity"; to: 0; duration: Theme.motionFast; easing.type: Easing.InCubic }
                    NumberAnimation { property: "x"; to: -6; duration: Theme.motionFast; easing.type: Easing.InCubic }
                }
            }
            move: Transition {
                NumberAnimation { properties: "x,y"; duration: Theme.motionBase; easing.type: Theme.easeEmphasis }
                NumberAnimation { property: "opacity"; to: 1; duration: Theme.motionFast }
            }
            displaced: Transition {
                NumberAnimation { properties: "x,y"; duration: Theme.motionBase; easing.type: Theme.easeEmphasis }
                // An add or remove cut short can leave a row faded; settle it.
                NumberAnimation { property: "opacity"; to: 1; duration: Theme.motionFast }
            }
            boundsBehavior: Flickable.StopAtBounds
            ScrollBar.vertical: ScrollBar { policy: ScrollBar.AsNeeded; width: 6 }

            delegate: Item {
                id: cell
                required property string key
                required property string json
                readonly property var modelData: JSON.parse(json)
                readonly property Item content: loader.item
                readonly property bool focused: list.activeFocus && side.cursor === key && side.dragKind === ""
                // The folder this row belongs to, for dropping a dragged chat on it.
                readonly property string folderPath: modelData.kind === "project" || modelData.kind === "missing" || modelData.kind === "more"
                                                     || modelData.kind === "shelf" || modelData.kind === "empty" ? (modelData.path || "")
                                                   : modelData.kind === "session" && !modelData.flat ? (modelData.project || "") : ""
                width: ListView.view.width
                height: loader.item ? loader.item.implicitHeight : side.rowHeight

                // A dragged chat over a folder: its chats light up with the heading.
                Rectangle {
                    anchors.fill: parent
                    visible: side.dragKind === "chat" && cell.modelData.kind !== "project" && side.dropPath.length > 0 && cell.folderPath === side.dropPath
                    radius: 8
                    color: Qt.rgba(Theme.accent.r, Theme.accent.g, Theme.accent.b, 0.06)
                }
                Loader {
                    id: loader
                    width: parent.width
                    sourceComponent: cell.modelData.kind === "project" ? projectHead
                                   : cell.modelData.kind === "group" ? groupHead
                                   : cell.modelData.kind === "session" ? sessionRow
                                   : cell.modelData.kind === "more" ? moreRow
                                   : cell.modelData.kind === "shelf" ? shelfRow
                                   : cell.modelData.kind === "section" ? sectionRow
                                   : cell.modelData.kind === "missing" ? missingRow : emptyRow
                }

                Component {
                    id: projectHead
                    SidebarFolderRow {
                        r: cell.modelData
                        host: side
                        focused: cell.focused
                    }
                }

                Component {
                    id: sessionRow
                    SessionRow {
                        host: side
                        focused: cell.focused
                        lifted: side.dragKind === "chat" && side.dragChat === cell.modelData.id
                        sessionId: cell.modelData.id
                        title: cell.modelData.title
                        draft: cell.modelData.id.indexOf("draft:") === 0
                        unsent: side.draftIds[cell.modelData.id] === true
                        indent: cell.modelData.flat ? 8 : 22
                        // Without project groups, say which folder the chat belongs to.
                        time: cell.modelData.flat ? Format.ellipsize(cell.modelData.folder, 12) + " · " + Format.relTime(cell.modelData.updatedAt)
                                                  : Format.relTime(cell.modelData.updatedAt)
                        active: cell.modelData.id === ipc.activeSession || (cell.modelData.id === ipc.currentDraft && ipc.activeSession.length === 0)
                        state: cell.modelData.state || "active"
                        pinned: cell.modelData.pinned === true
                        shared: cell.modelData.shared === true
                        snoozedUntil: cell.modelData.snoozedUntil || 0
                        unread: cell.modelData.unread === true
                        snippet: cell.modelData.snippet || ""
                        projectPath: cell.modelData.project || ""
                    }
                }

                // "Pinned" / "Folders" headings. While a folder is dragged an empty group says
                // what dropping there does.
                Component {
                    id: sectionRow
                    Item {
                        readonly property var r: cell.modelData
                        implicitHeight: side.sectionHeight
                        Row {
                            anchors.left: parent.left
                            anchors.leftMargin: 10
                            anchors.bottom: parent.bottom
                            anchors.bottomMargin: 6
                            spacing: 6
                            Icon {
                                visible: parent.parent.r.key === "pinned"
                                anchors.verticalCenter: parent.verticalCenter
                                name: "pin"
                                size: 11
                                color: Theme.textDim
                            }
                            Text {
                                anchors.verticalCenter: parent.verticalCenter
                                text: parent.parent.r.key === "pinned" ? side.tr("PinnedFolders", "Pinned") : side.tr("OtherFolders", "Others")
                                color: Theme.textDim
                                font.family: Theme.sans
                                font.pixelSize: 11
                                font.weight: Font.DemiBold
                                font.capitalization: Font.AllUppercase
                                font.letterSpacing: 0.6
                            }
                        }
                        Text {
                            visible: parent.r.dragging && parent.r.empty
                            anchors.right: parent.right
                            anchors.rightMargin: 10
                            anchors.bottom: parent.bottom
                            anchors.bottomMargin: 6
                            text: parent.r.key === "pinned" ? side.tr("DropToPin", "Drop here to pin") : side.tr("DropToUnpin", "Drop here to unpin")
                            color: Theme.accentSecondary
                            font.family: Theme.sans
                            font.pixelSize: 11
                            font.italic: true
                        }
                    }
                }

                // "3 settled" / "2 snoozed" under a project's open threads; click to show them.
                Component {
                    id: shelfRow
                    Rectangle {
                        id: shelf
                        readonly property var r: cell.modelData
                        implicitHeight: 28
                        radius: 8
                        color: shelfArea.containsMouse ? Theme.hover : "transparent"
                        border.width: cell.focused ? 1 : 0
                        border.color: Qt.rgba(Theme.accent.r, Theme.accent.g, Theme.accent.b, 0.7)
                        Row {
                            anchors.left: parent.left
                            anchors.leftMargin: 32
                            anchors.verticalCenter: parent.verticalCenter
                            spacing: 6
                            Icon {
                                anchors.verticalCenter: parent.verticalCenter
                                name: shelf.r.shelf === "settled" ? "check-circle" : "clock"
                                size: 13
                                color: Theme.textDim
                            }
                            Text {
                                anchors.verticalCenter: parent.verticalCenter
                                text: shelf.r.shelf === "settled"
                                      ? side.tr("SettledCount", "{n} settled", { n: shelf.r.count })
                                      : side.tr("SnoozedCount", "{n} snoozed", { n: shelf.r.count })
                                color: shelfArea.containsMouse ? Theme.text : Theme.textDim
                                font.family: Theme.sans
                                font.pixelSize: 13
                            }
                            Icon {
                                anchors.verticalCenter: parent.verticalCenter
                                name: "chevron-right"
                                size: 12
                                color: Theme.textDim
                                rotation: shelf.r.open ? 90 : 0
                                Behavior on rotation { NumberAnimation { duration: Theme.motionFast; easing.type: Theme.easeOut } }
                            }
                        }
                        MouseArea {
                            id: shelfArea
                            anchors.fill: parent
                            hoverEnabled: true
                            cursorShape: Qt.PointingHandCursor
                            onClicked: { side.cursor = cell.key; side.activate(shelf.r) }
                        }
                        Behavior on color { ColorAnimation { duration: Theme.motionFast } }
                    }
                }

                // Day (or "Running now") heading when chats are grouped by date
                Component {
                    id: groupHead
                    Rectangle {
                        id: group
                        readonly property var r: cell.modelData
                        implicitHeight: 30
                        radius: 8
                        color: groupArea.containsMouse ? Theme.hover : "transparent"
                        border.width: cell.focused ? 1 : 0
                        border.color: Qt.rgba(Theme.accent.r, Theme.accent.g, Theme.accent.b, 0.7)
                        Behavior on color { ColorAnimation { duration: Theme.motionFast } }
                        RowLayout {
                            anchors.fill: parent
                            anchors.leftMargin: 6
                            anchors.rightMargin: 10
                            spacing: 6
                            Item {
                                Layout.preferredWidth: 18
                                Layout.preferredHeight: 18
                                Icon {
                                    anchors.centerIn: parent
                                    name: "chevron-right"
                                    size: 13
                                    color: Theme.textDim
                                    rotation: group.r.collapsed ? 0 : 90
                                    Behavior on rotation { NumberAnimation { duration: Theme.motionFast; easing.type: Theme.easeOut } }
                                }
                            }
                            Icon {
                                id: groupSpin
                                visible: group.r.key === "running"
                                name: group.r.waiting ? "alert-circle" : "loader"
                                size: 13
                                color: group.r.waiting ? Theme.warning : Theme.accentSecondary
                                RotationAnimator on rotation { running: groupSpin.visible && !group.r.waiting; from: 0; to: 360; duration: 1000; loops: Animation.Infinite }
                            }
                            Icon {
                                visible: group.r.key === "pinned"
                                name: "pin"
                                size: 12
                                color: Theme.accentSecondary
                            }
                            Text {
                                Layout.fillWidth: true
                                text: group.r.label
                                elide: Text.ElideRight
                                color: group.r.key === "running" ? Theme.accentSecondary : (groupArea.containsMouse ? Theme.text : Theme.textSecondary)
                                font.family: Theme.sans
                                font.pixelSize: 13
                                font.weight: Font.DemiBold
                            }
                            Text {
                                text: group.r.count
                                color: Theme.textDim
                                font.family: Theme.sans
                                font.pixelSize: 12
                                font.features: { "tnum": 1 }
                            }
                        }
                        MouseArea {
                            id: groupArea
                            anchors.fill: parent
                            hoverEnabled: true
                            cursorShape: Qt.PointingHandCursor
                            onClicked: { side.cursor = cell.key; side.toggleGroup(group.r) }
                        }
                    }
                }

                Component {
                    id: moreRow
                    Rectangle {
                        implicitHeight: 28
                        radius: 8
                        color: moreArea.containsMouse ? Theme.hover : "transparent"
                        border.width: cell.focused ? 1 : 0
                        border.color: Qt.rgba(Theme.accent.r, Theme.accent.g, Theme.accent.b, 0.7)
                        Behavior on color { ColorAnimation { duration: Theme.motionFast } }
                        Row {
                            anchors.left: parent.left
                            anchors.leftMargin: 32
                            anchors.verticalCenter: parent.verticalCenter
                            spacing: 6
                            Icon {
                                anchors.verticalCenter: parent.verticalCenter
                                name: cell.modelData.less ? "chevron-up" : "chevron-down"
                                size: 13
                                color: moreArea.containsMouse ? Theme.text : Theme.textDim
                            }
                            Text {
                                anchors.verticalCenter: parent.verticalCenter
                                text: cell.modelData.less ? side.tr("ShowFewer", "Show fewer")
                                                          : side.tr("ShowMore", "Show {n} more", { n: cell.modelData.hidden })
                                color: moreArea.containsMouse ? Theme.text : Theme.textDim
                                font.family: Theme.sans
                                font.pixelSize: 13
                            }
                        }
                        MouseArea {
                            id: moreArea
                            anchors.fill: parent
                            hoverEnabled: true
                            cursorShape: Qt.PointingHandCursor
                            onClicked: { side.cursor = cell.key; side.activate(cell.modelData) }
                        }
                    }
                }

                // The folder is gone: the fixes right under its name.
                Component {
                    id: missingRow
                    Rectangle {
                        implicitHeight: 30
                        radius: 8
                        color: "transparent"
                        border.width: cell.focused ? 1 : 0
                        border.color: Qt.rgba(Theme.accent.r, Theme.accent.g, Theme.accent.b, 0.7)
                        Row {
                            anchors.left: parent.left
                            anchors.leftMargin: 32
                            anchors.verticalCenter: parent.verticalCenter
                            spacing: 14
                            LinkButton {
                                text: side.tr("LocateShort", "Locate…")
                                onClicked: ipc.requestPanel("locate:" + cell.modelData.path)
                            }
                            LinkButton {
                                text: ipc.projectsChecking ? side.tr("CheckingFolder", "Checking…") : side.tr("CheckAgain", "Check again")
                                tint: Theme.textSecondary
                                onClicked: ipc.checkProjects(true)
                            }
                            LinkButton {
                                visible: !cell.modelData.scratch
                                text: side.tr("RemoveShort", "Remove")
                                tint: Theme.textDim
                                onClicked: ipc.removeProject(cell.modelData.path)
                            }
                        }
                    }
                }

                Component {
                    id: emptyRow
                    Item {
                        implicitHeight: 28
                        Row {
                            anchors.left: parent.left
                            anchors.leftMargin: 32
                            anchors.verticalCenter: parent.verticalCenter
                            spacing: 10
                            Text {
                                text: cell.modelData.allSettled ? side.tr("AllSettled", "All settled. Nice.")
                                                                : side.tr("NoChatsYet", "No chats yet")
                                color: Theme.textDim
                                font.family: Theme.sans
                                font.pixelSize: 13
                            }
                            LinkButton {
                                visible: !cell.modelData.allSettled && (cell.modelData.path || "").length > 0
                                anchors.verticalCenter: parent.verticalCenter
                                text: side.tr("StartChat", "Start one")
                                onClicked: side.newChatInRequested(cell.modelData.path)
                            }
                        }
                    }
                }
            }

            // Nothing to show: loading, no match, empty filter, or a first start.
            Item {
                visible: side.rows.length === 0
                anchors.fill: parent

                // Loading: quiet placeholders where the chats will be.
                Column {
                    visible: !ipc.workspaceReady
                    anchors.left: parent.left
                    anchors.right: parent.right
                    anchors.top: parent.top
                    anchors.topMargin: 6
                    spacing: 8
                    Repeater {
                        model: 7
                        delegate: Rectangle {
                            required property int index
                            x: index % 3 === 0 ? 6 : 28
                            width: (index % 3 === 0 ? 0.55 : 0.78 - (index % 2) * 0.18) * parent.width
                            height: 14
                            radius: 7
                            color: Theme.hover
                            SequentialAnimation on opacity {
                                loops: Animation.Infinite
                                running: !ipc.workspaceReady
                                NumberAnimation { to: 0.45; duration: 700; easing.type: Easing.InOutSine }
                                NumberAnimation { to: 1.0; duration: 700; easing.type: Easing.InOutSine }
                            }
                        }
                    }
                }

                ColumnLayout {
                    visible: ipc.workspaceReady
                    anchors.left: parent.left
                    anchors.right: parent.right
                    anchors.top: parent.top
                    anchors.topMargin: 28
                    anchors.leftMargin: 16
                    anchors.rightMargin: 16
                    spacing: 8
                    readonly property string kind: side.query.length > 0 ? "search" : (side.filterMode !== "all" ? "filter" : "first")
                    Rectangle {
                        Layout.alignment: Qt.AlignHCenter
                        width: 44
                        height: 44
                        radius: 22
                        color: Theme.hover
                        Icon {
                            anchors.centerIn: parent
                            name: parent.parent.kind === "search" ? "search"
                                : side.filterMode === "running" ? "loader"
                                : side.filterMode === "pinned" ? "pin"
                                : side.filterMode === "unread" ? "check-circle" : "message-square"
                            size: 20
                            color: Theme.textDim
                        }
                    }
                    Text {
                        Layout.fillWidth: true
                        horizontalAlignment: Text.AlignHCenter
                        wrapMode: Text.WordWrap
                        text: parent.kind === "search" ? side.t("ChatsNoMatch").replace("{q}", side.query)
                            : parent.kind === "filter" ? (side.filterMode === "unread" ? side.tr("NoUnread", "You're all caught up")
                                                        : side.filterMode === "running" ? side.tr("NoRunning", "Nothing is running")
                                                        : side.tr("NoPinned", "No pinned chats"))
                            : side.t("ChatsEmpty")
                        color: Theme.textSecondary
                        font.family: Theme.sans
                        font.pixelSize: 14
                        font.weight: Font.Medium
                    }
                    Text {
                        Layout.fillWidth: true
                        visible: parent.kind !== "search"
                        horizontalAlignment: Text.AlignHCenter
                        wrapMode: Text.WordWrap
                        text: parent.kind === "filter" ? (side.filterMode === "pinned" ? side.tr("NoPinnedHint", "Pin a chat from its menu to keep it here.")
                                                         : side.filterMode === "running" ? side.tr("NoRunningHint", "Chats working in the background show here.")
                                                         : side.tr("NoUnreadHint", "New replies show here."))
                            : side.tr("FirstStartHint", "Start a chat, or add a project folder to work in.")
                        color: Theme.textDim
                        font.family: Theme.sans
                        font.pixelSize: 12
                    }
                    Row {
                        Layout.alignment: Qt.AlignHCenter
                        Layout.topMargin: 4
                        spacing: 16
                        LinkButton {
                            visible: parent.parent.kind === "search"
                            text: side.tr("ClearSearch", "Clear search")
                            onClicked: filter.text = ""
                        }
                        LinkButton {
                            visible: parent.parent.kind === "filter"
                            text: side.tr("ShowAllChats", "Show all chats")
                            onClicked: side.filterMode = "all"
                        }
                        LinkButton {
                            visible: parent.parent.kind === "first"
                            text: side.t("NewChat")
                            onClicked: side.newChatRequested()
                        }
                        LinkButton {
                            visible: parent.parent.kind === "first"
                            text: side.tr("AddFolder", "Add folder")
                            onClicked: side.addProjectRequested()
                        }
                    }
                }
            }
        }

        Rectangle { Layout.fillWidth: true; Layout.preferredHeight: 1; color: Theme.borderSubtle }

        // Usage meter
        ColumnLayout {
            Layout.fillWidth: true
            Layout.leftMargin: 6
            Layout.rightMargin: 6
            Layout.topMargin: 6
            spacing: 5
            Rectangle {
                Layout.fillWidth: true
                Layout.preferredHeight: 3
                radius: 2
                color: Theme.active
                Rectangle {
                    width: ipc.sessionPercent > 0 ? Math.max(3, parent.width * Math.min(1, ipc.sessionPercent / 100)) : 0
                    height: parent.height
                    radius: 2
                    color: Theme.accent
                    Behavior on width { NumberAnimation { duration: 300 } }
                }
            }
            RowLayout {
                Layout.fillWidth: true
                Text {
                    text: side.t("SessionUsage").replace("{n}", Format.pct(ipc.sessionPercent))
                    color: Theme.textSecondary
                    font.family: Theme.sans
                    font.pixelSize: 12
                }
                Item { Layout.fillWidth: true }
                Text {
                    visible: ipc.sessionResetsAt.length > 0
                    text: side.t("ResetsIn").replace("{n}", Format.countdown(ipc.sessionResetsAt))
                    color: Theme.textDim
                    font.family: Theme.sans
                    font.pixelSize: 12
                }
            }
        }

        // Account card
        Rectangle {
            id: accountCard
            Layout.fillWidth: true
            Layout.preferredHeight: 52
            radius: 8
            color: (cardArea.containsMouse || accountMenu.opened) ? Theme.hover : "transparent"
            RowLayout {
                // Above the card's click area, so the Pilot button gets its own clicks; the rest
                // of the row has no mouse handling and passes clicks through to open the menu.
                z: 2
                anchors.fill: parent
                anchors.leftMargin: 8
                anchors.rightMargin: 8
                spacing: 10
                Avatar { size: 32; source: ipc.avatarUrl; name: ipc.username }
                ColumnLayout {
                    Layout.fillWidth: true
                    spacing: 0
                    Text {
                        Layout.fillWidth: true
                        text: ipc.username
                        elide: Text.ElideRight
                        color: Theme.text
                        font.family: Theme.sans
                        font.pixelSize: 14
                    }
                    Text {
                        Layout.fillWidth: true
                        text: {
                            const plan = ipc.plan.length > 0 ? ipc.plan : side.t("FreePlan")
                            const end = Format.expiry(ipc.periodEnd)
                            return end.length > 0 && ipc.isPremium ? plan + " · " + end : plan
                        }
                        elide: Text.ElideRight
                        color: Theme.textDim
                        font.family: Theme.sans
                        font.pixelSize: 12
                    }
                }
                // Serika Pilot, beside your profile: lets Serika control this computer in the open chat.
                IconButton {
                    implicitWidth: 30
                    implicitHeight: 30
                    icon: "mouse-pointer"
                    iconSize: 16
                    active: ipc.pilotMode
                    tip: (ipc.pilotMode ? Format.tr(side.dict, "PilotOff", "Turn off Serika Pilot") : Format.tr(side.dict, "PilotOn", "Serika Pilot: let Serika control this computer"))
                         + (Qt.platform.os === "osx" ? "  ⌘⇧P" : "  Ctrl+Shift+P")
                    onClicked: ipc.pilotMode = !ipc.pilotMode
                }
                Icon { name: "chevron-up"; size: 16; color: Theme.textDim }
            }
            MouseArea {
                id: cardArea
                anchors.fill: parent
                hoverEnabled: true
                cursorShape: Qt.PointingHandCursor
                onClicked: accountMenu.opened ? accountMenu.close() : accountMenu.open()
            }
            AccountMenu {
                id: accountMenu
                y: -height - 6
                width: accountCard.width
                onSettingsRequested: (tab) => side.settingsRequested(tab)
            }
        }

        RowLayout {
            Layout.alignment: Qt.AlignHCenter
            spacing: 16
            Text {
                text: side.t("Terms")
                color: Theme.textDim
                font.family: Theme.sans
                font.pixelSize: 11
                MouseArea { anchors.fill: parent; cursorShape: Qt.PointingHandCursor; onClicked: Qt.openUrlExternally("https://serika.dev/terms") }
            }
            Text {
                text: side.t("Privacy")
                color: Theme.textDim
                font.family: Theme.sans
                font.pixelSize: 11
                MouseArea { anchors.fill: parent; cursorShape: Qt.PointingHandCursor; onClicked: Qt.openUrlExternally("https://serika.dev/privacy") }
            }
        }
    }

    // What you are dragging, under the pointer.
    Item {
        id: ghostLayer
        anchors.fill: parent
        z: 100
        visible: side.dragKind !== ""

        // A folder: the row itself, lifted.
        Rectangle {
            id: folderGhost
            visible: side.dragKind === "folder"
            readonly property bool pinnedNow: {
                const f = side.dragOrder.filter(function (o) { return o.path === side.dragPath })[0]
                return f ? f.pinned : false
            }
            x: list.mapToItem(side, 0, 0).x
            width: list.width
            height: side.rowHeight
            y: Math.max(list.mapToItem(side, 0, 0).y - side.rowHeight / 2,
                        Math.min(list.mapToItem(side, 0, list.height).y - side.rowHeight / 2, side.dragPoint.y - side.grabY - side.dragShift))
            // Glides to its slot as the list folds, then follows the pointer exactly.
            Behavior on y { enabled: ghostSettle.running; NumberAnimation { duration: Theme.motionBase; easing.type: Theme.easeEmphasis } }
            Timer { id: ghostSettle; interval: Theme.motionBase }
            radius: 8
            color: Theme.raised
            border.width: 1
            border.color: Qt.rgba(Theme.accent.r, Theme.accent.g, Theme.accent.b, 0.55)
            scale: visible ? 1.02 : 1
            Behavior on scale { NumberAnimation { duration: Theme.motionFast; easing.type: Theme.easeOut } }
            // Soft shadow
            Rectangle {
                z: -1
                anchors.fill: parent
                anchors.topMargin: 3
                anchors.bottomMargin: -5
                anchors.leftMargin: 2
                anchors.rightMargin: 2
                radius: 10
                color: Theme.light ? "#22000000" : "#66000000"
            }
            RowLayout {
                anchors.fill: parent
                anchors.leftMargin: 30
                anchors.rightMargin: 12
                spacing: 8
                Icon {
                    name: folderGhost.pinnedNow ? "pin" : "folder"
                    size: folderGhost.pinnedNow ? 14 : 16
                    color: folderGhost.pinnedNow ? Theme.accentSecondary : Theme.textSecondary
                }
                Text {
                    Layout.fillWidth: true
                    text: side.dragRow.name || ""
                    elide: Text.ElideRight
                    color: Theme.text
                    font.family: Theme.sans
                    font.pixelSize: 14
                    font.weight: Font.DemiBold
                }
                Text {
                    text: (side.dragRow.total || 0) > 0 ? side.tr("ChatCount", "{n} chats", { n: side.dragRow.total }) : ""
                    color: Theme.textDim
                    font.family: Theme.sans
                    font.pixelSize: 12
                }
            }
        }

        // A chat: a small card with its title and where it would go.
        Rectangle {
            id: chatGhost
            visible: side.dragKind === "chat"
            x: Math.min(side.width - width - 6, side.dragPoint.x + 14)
            y: side.dragPoint.y + 10
            width: Math.min(side.width - 24, chatGhostCol.implicitWidth + 24)
            height: chatGhostCol.implicitHeight + 14
            radius: 10
            color: Theme.raised
            border.width: 1
            border.color: side.dropPath.length > 0 ? Qt.rgba(Theme.accent.r, Theme.accent.g, Theme.accent.b, 0.7) : Theme.border
            Rectangle {
                z: -1
                anchors.fill: parent
                anchors.topMargin: 3
                anchors.bottomMargin: -5
                radius: 12
                color: Theme.light ? "#22000000" : "#66000000"
            }
            Column {
                id: chatGhostCol
                anchors.left: parent.left
                anchors.leftMargin: 12
                anchors.verticalCenter: parent.verticalCenter
                width: Math.min(implicitWidth, side.width - 48)
                spacing: 2
                Row {
                    spacing: 7
                    Icon { anchors.verticalCenter: parent.verticalCenter; name: "message-square"; size: 13; color: Theme.textSecondary }
                    Text {
                        anchors.verticalCenter: parent.verticalCenter
                        width: Math.min(implicitWidth, side.width - 80)
                        text: side.dragTitle
                        elide: Text.ElideRight
                        color: Theme.text
                        font.family: Theme.sans
                        font.pixelSize: 13
                        font.weight: Font.Medium
                    }
                }
                Text {
                    text: {
                        if (side.dropPath.length === 0) return side.tr("DropOnFolder", "Drop on a folder to move it")
                        const head = side.rows.filter(function (r) { return r.kind === "project" && r.path === side.dropPath })[0]
                        return side.tr("MoveToFolder", "Move to {name}", { name: head ? head.name : "" })
                    }
                    color: side.dropPath.length > 0 ? Theme.accentSecondary : Theme.textDim
                    font.family: Theme.sans
                    font.pixelSize: 11
                }
            }
        }
    }

    // Collapsed rail
    ColumnLayout {
        anchors.fill: parent
        anchors.topMargin: 10
        anchors.bottomMargin: 10
        spacing: 4
        opacity: side.width < 120 ? 1 : 0
        visible: opacity > 0
        Behavior on opacity { NumberAnimation { duration: 120 } }

        IconButton { Layout.alignment: Qt.AlignHCenter; icon: "sidebar"; tip: side.tr("OpenSidebar", "Open sidebar"); onClicked: side.toggleRequested() }
        IconButton { Layout.alignment: Qt.AlignHCenter; icon: "edit"; tip: side.t("NewChat"); onClicked: side.newChatRequested() }
        IconButton {
            Layout.alignment: Qt.AlignHCenter
            icon: "search"
            tip: side.t("SearchChats")
            onClicked: { side.toggleRequested(); Qt.callLater(side.focusSearch) }
        }
        IconButton { Layout.alignment: Qt.AlignHCenter; icon: "folder-plus"; tip: side.tr("AddProject", "Add project folder"); onClicked: side.addProjectRequested() }
        Item { Layout.fillHeight: true }
        IconButton { Layout.alignment: Qt.AlignHCenter; icon: "pie-chart"; onClicked: side.settingsRequested("account") }
        Avatar {
            Layout.alignment: Qt.AlignHCenter
            Layout.topMargin: 4
            size: 32
            source: ipc.avatarUrl
            name: ipc.username
            MouseArea { anchors.fill: parent; cursorShape: Qt.PointingHandCursor; onClicked: side.toggleRequested() }
        }
    }
}
