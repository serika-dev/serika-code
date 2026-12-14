import QtQuick
import QtQuick.Controls
import QtQuick.Dialogs
import QtQuick.Layouts

// Open a project, find one on this computer, make a new folder or clone a repository.
// Keyboard first: type to filter, ↑↓ to move, Enter to open, Esc to go back or close.
Popup {
    id: picker
    // A project was opened (the composer can take focus again).
    signal chosen()

    readonly property var dict: ipc.strings
    function t(key, fallback, values) { return Format.tr(dict, key, fallback, values) }

    property string view: "list"            // list | new | clone
    property int selected: 0
    property alias query: search.text

    // New folder
    property string newParent: ""
    property bool newGit: true
    property bool newBusy: false
    property string newError: ""
    // Clone
    property string cloneParent: ""
    property bool cloneNameEdited: false
    readonly property var clone: ipc.cloneState
    readonly property bool cloning: clone.running === true
    readonly property string cloneError: clone.error || ""

    function openView(which) {
        view = which || "list"
        if (!opened) open()
        else enterView()
    }
    function show(which) {
        view = which
        enterView()
    }
    function enterView() {
        if (view === "new") {
            if (!newParent) newParent = ipc.defaultProjectParent
            newError = ""
            Qt.callLater(newName.focusInput)
        } else if (view === "clone") {
            if (!cloneParent) cloneParent = ipc.defaultProjectParent
            Qt.callLater(cloneUrl.focusInput)
        } else {
            Qt.callLater(search.forceActiveFocus)
        }
    }
    function back() {
        if (view !== "list") {
            if (cloning) return
            ipc.resetClone()
            show("list")
        } else if (query.length > 0) {
            query = ""
        } else {
            close()
        }
    }

    // ---- Rows -------------------------------------------------------------------------------

    function norm(p) { return (p || "").replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase() }
    function looksLikeRepo(q) {
        return /^(https?:\/\/|ssh:\/\/|git:\/\/|git@)/i.test(q) || /^(github\.com|gitlab\.com|bitbucket\.org|codeberg\.org)\//i.test(q)
    }
    function repoName(url) {
        const parts = (url || "").trim().replace(/\/+$/, "").replace(/\.git$/i, "").split(/[\/:\\]/)
        return parts.length > 0 ? parts[parts.length - 1] : ""
    }
    function shortRoot(path) {
        const parts = (path || "").replace(/\\/g, "/").split("/").filter(function (s) { return s.length > 0 })
        return parts.slice(-2).join("/")
    }
    function score(q, name, path) {
        if (!q) return 1
        const n = (name || "").toLowerCase()
        if (n.indexOf(q) === 0) return 4
        if (n.indexOf(q) >= 0) return 3
        if (norm(path).indexOf(q) >= 0) return 2
        // Letters in order: "sfr" finds storefront.
        let at = 0
        for (let i = 0; i < n.length && at < q.length; ++i) if (n[i] === q[at]) ++at
        return at === q.length ? 1 : 0
    }

    readonly property var rows: {
        const q = query.trim().toLowerCase()
        const out = []
        const raw = query.trim()
        if (raw.length > 0 && looksLikeRepo(raw))
            out.push({ kind: "action", id: "a:clone", icon: "download-cloud",
                       name: t("CloneThis", "Clone {name}", { name: repoName(raw) || raw }),
                       detail: t("CloneInto", "into {place}", { place: shortRoot(ipc.defaultProjectParent) || "…" }) })

        const recents = (ipc.projects || []).filter(function (p) { return !p.scratch }).map(function (p) {
            return { kind: "project", id: "p:" + p.path, name: p.name || "", path: p.path || "",
                     branch: ipc.projectBranches[p.key] || ipc.projectBranches[p.path] || "", time: p.lastUsed || 0, missing: p.exists === false,
                     current: p.current === true, chats: p.sessionCount || 0, s: score(q, p.name, p.path) }
        }).filter(function (r) { return r.s > 0 })
        if (q) recents.sort(function (a, b) { return b.s - a.s })
        if (recents.length > 0) {
            out.push({ kind: "label", id: "l:recent", label: t("RecentProjects", "Recent projects") })
            recents.forEach(function (r) { out.push(r) })
        }

        const known = {}
        ;(ipc.projects || []).forEach(function (p) { known[norm(p.path)] = true })
        const found = (ipc.suggestions || []).filter(function (r) { return !known[norm(r.path)] }).map(function (r) {
            return { kind: "repo", id: "r:" + r.path, name: r.name || "", path: r.path || "", branch: r.branch || "",
                     time: r.modified || 0, s: score(q, r.name, r.path) }
        }).filter(function (r) { return r.s > 0 })
        if (q) found.sort(function (a, b) { return b.s - a.s })
        if (found.length > 0 || (!q && (ipc.suggestionsLoading || recents.length > 0))) {
            out.push({ kind: "label", id: "l:found", label: t("SuggestedFolders", "Found on this computer"), suggest: true })
            found.forEach(function (r) { out.push(r) })
            if (found.length === 0 && ipc.suggestionsLoading) {
                out.push({ kind: "skeleton", id: "s:1" })
                out.push({ kind: "skeleton", id: "s:2" })
            } else if (found.length === 0) {
                const roots = (ipc.scanRoots || []).slice(0, 3).map(picker.shortRoot).join(", ")
                out.push({ kind: "note", id: "n:none",
                           label: roots.length > 0 ? t("NoReposIn", "No other git repositories in {roots}.", { roots: roots })
                                                   : t("NoRepos", "No other git repositories found.") })
            }
        }
        return out
    }
    readonly property var picks: rows.filter(function (r) { return r.kind === "project" || r.kind === "repo" || r.kind === "action" })
    readonly property var pick: picks.length > 0 ? picks[Math.min(selected, picks.length - 1)] : null

    function move(step) {
        if (picks.length === 0) return
        selected = (Math.min(selected, picks.length - 1) + step + picks.length) % picks.length
        for (let i = 0; i < rows.length; ++i) {
            if (rows[i].id === picks[selected].id) { list.positionViewAtIndex(i, ListView.Contain); break }
        }
        // The first row under a heading brings the heading along.
        if (selected === 0) list.positionViewAtBeginning()
    }
    function selectId(id) {
        for (let i = 0; i < picks.length; ++i) if (picks[i].id === id) { selected = i; return }
    }
    function activate(row) {
        if (!row) return
        if (row.kind === "action") {
            const url = query.trim()
            cloneUrl.text = url
            cloneName.text = repoName(url)
            cloneNameEdited = false
            show("clone")
            return
        }
        if (row.kind === "project" && row.missing) {
            close()
            ipc.requestPanel("locate:" + row.path)
            return
        }
        close()
        if (row.kind === "project") ipc.newChatIn(row.path)
        else ipc.openProject(row.path)
        chosen()
    }
    function browse() {
        close()
        browseDialog.open()
    }
    function createFolder() {
        if (newBusy) return
        const problem = nameProblem(newName.text)
        if (problem) { newError = problem; return }
        newError = ""
        newBusy = true
        ipc.createProjectFolder(newParent, newName.text.trim(), newGit)
    }
    function nameProblem(name) {
        const n = (name || "").trim()
        if (!n) return t("NameNeeded", "Give the folder a name.")
        if (/[<>:"\/\\|?*]/.test(n)) return t("NameChars", "A folder name cannot contain < > : \" / \\ | ? *")
        if (/\.$/.test(n) || n === "." || n === "..") return t("NameDot", "A folder name cannot end with a dot.")
        return ""
    }
    function startClone() {
        if (cloning || cloneUrl.text.trim().length === 0) return
        const name = cloneName.text.trim() || repoName(cloneUrl.text)
        ipc.cloneProject(cloneUrl.text.trim(), cloneParent, name)
    }
    // Something typed in the forms, for screenshots (--popup projects-new / projects-clone).
    function demoFill(which) {
        if (which === "new") {
            newName.text = "weather-dashboard"
        } else {
            cloneUrl.text = which === "clone-error" ? "https://github.com/serika-dev/missing-repo.git"
                                                    : "https://github.com/serika-dev/serika-ui.git"
            startClone()
        }
    }
    function joinPath(parent, name) {
        if (!parent) return name
        const sep = parent.indexOf("\\") >= 0 ? "\\" : "/"
        return parent.replace(/[\\\/]+$/, "") + sep + name
    }

    // Stable colours for project initials.
    readonly property var swatches: ["#8b5cf6", "#3b82f6", "#06b6d4", "#10b981", "#84cc16", "#f59e0b", "#f97316", "#f43f5e", "#ec4899", "#6366f1"]
    function tone(name) {
        let h = 7
        const s = (name || "").toLowerCase()
        for (let i = 0; i < s.length; ++i) h = (h * 31 + s.charCodeAt(i)) >>> 0
        return swatches[h % swatches.length]
    }
    function initials(name) {
        const words = (name || "?").split(/[-_.\s]+/).filter(function (w) { return w.length > 0 })
        if (words.length === 0) return "?"
        const first = words[0].charAt(0).toUpperCase()
        return words.length > 1 ? first + words[1].charAt(0).toUpperCase() : first
    }

    // ---- Popup ------------------------------------------------------------------------------

    parent: Overlay.overlay
    modal: true
    focus: true
    padding: 0
    width: Math.min(660, parent.width - 48)
    // As tall as the list needs, within reason; empty states keep a calm minimum.
    readonly property real listHeight: Math.max(340, Math.min(600, 56 + 1 + 12 + list.contentHeight + 52))
    readonly property real formHeight: 56 + 1 + 48 + 61
        + (view === "new" ? newForm.implicitHeight
                          : cloneForm.implicitHeight + (progressCard.showing ? progressCard.targetHeight + 16 : 0))
    height: Math.min(view === "list" ? listHeight : formHeight, parent.height - 64)
    x: Math.round((parent.width - width) / 2)
    y: Math.round(Math.max(32, Math.min(parent.height * 0.12, parent.height - height - 32)))
    Behavior on height { enabled: picker.opened; NumberAnimation { duration: Theme.motionBase; easing.type: Theme.easeEmphasis } }
    // Esc goes back a step before it closes (handled below).
    closePolicy: picker.cloning ? Popup.NoAutoClose : Popup.CloseOnPressOutside

    onAboutToShow: {
        query = ""
        selected = 0
        newError = ""
        newBusy = false
        ipc.suggestProjects(false)
        enterView()
    }
    onClosed: {
        if (!cloning) ipc.resetClone()
        view = "list"
    }

    Overlay.modal: Rectangle {
        color: Qt.rgba(0, 0, 0, Theme.light ? 0.28 : 0.45)
        Behavior on opacity { NumberAnimation { duration: Theme.motionBase } }
    }
    background: Rectangle {
        radius: 16
        color: Theme.raised
        border.width: 1
        border.color: Theme.border
    }
    enter: Transition {
        NumberAnimation { property: "opacity"; from: 0; to: 1; duration: Theme.motionBase; easing.type: Theme.easeOut }
        NumberAnimation { property: "scale"; from: 0.96; to: 1; duration: Theme.motionSlow; easing.type: Theme.easeEmphasis }
    }
    exit: Transition {
        NumberAnimation { property: "opacity"; to: 0; duration: Theme.motionFast; easing.type: Easing.InCubic }
        NumberAnimation { property: "scale"; to: 0.98; duration: Theme.motionFast; easing.type: Easing.InCubic }
    }

    Connections {
        target: ipc
        // The suggested place for new folders arrives with the scan.
        function onSuggestionsChanged() {
            if (!picker.newParent) picker.newParent = ipc.defaultProjectParent
            if (!picker.cloneParent) picker.cloneParent = ipc.defaultProjectParent
        }
        function onProjectFolderResult(ok, pathOrError) {
            picker.newBusy = false
            if (!picker.opened || picker.view !== "new") return
            if (ok) {
                picker.close()
                picker.chosen()
            } else {
                picker.newError = pathOrError
            }
        }
        function onCloneStateChanged() {
            if (ipc.cloneState.done === true && picker.opened && picker.view === "clone") {
                picker.close()
                picker.chosen()
            }
        }
    }

    FolderDialog {
        id: browseDialog
        title: picker.t("PaletteFolder", "Open a project folder")
        onAccepted: { ipc.addProject(selectedFolder); picker.chosen() }
    }
    FolderDialog {
        id: parentDialog
        property string forView: "new"
        title: picker.t("ChooseLocation", "Where should it go?")
        onAccepted: {
            const path = ipc.localPath(selectedFolder)
            if (forView === "new") picker.newParent = path
            else picker.cloneParent = path
        }
    }
    function chooseParent(forView) {
        parentDialog.forView = forView
        const start = forView === "new" ? newParent : cloneParent
        if (start) parentDialog.currentFolder = ipc.folderUrl(start)
        parentDialog.open()
    }

    // ---- Pieces -----------------------------------------------------------------------------

    component SectionText: Text {
        color: Theme.textDim
        font.family: Theme.sans
        font.pixelSize: 11
        font.weight: Font.Medium
        font.capitalization: Font.AllUppercase
        font.letterSpacing: 0.6
    }
    component Spinner: Icon {
        name: "loader"
        size: 13
        color: Theme.textDim
        RotationAnimator on rotation { from: 0; to: 360; duration: 1100; loops: Animation.Infinite; running: !Theme.reduceMotion }
    }
    component BranchChip: Rectangle {
        id: chip
        property string branch: ""
        visible: branch.length > 0
        implicitWidth: Math.min(200, 6 + 11 + 4 + branchText.implicitWidth + 7)
        implicitHeight: 19
        radius: 6
        color: Theme.hover
        border.width: 1
        border.color: Theme.borderSubtle
        Icon { id: branchIcon; x: 6; anchors.verticalCenter: parent.verticalCenter; name: "git-branch"; size: 11; color: Theme.textDim }
        Text {
            id: branchText
            anchors.left: branchIcon.right
            anchors.leftMargin: 4
            anchors.right: parent.right
            anchors.rightMargin: 7
            anchors.verticalCenter: parent.verticalCenter
            text: chip.branch
            elide: Text.ElideRight
            color: Theme.textSecondary
            font.family: Theme.mono
            font.pixelSize: 11
        }
    }
    component FolderAvatar: Rectangle {
        property string name: ""
        property bool dim: false
        property color tint: "#8b5cf6"
        property string letters: "?"
        implicitWidth: 36
        implicitHeight: 36
        radius: 10
        color: dim ? Theme.hover : Qt.rgba(tint.r, tint.g, tint.b, Theme.light ? 0.13 : 0.17)
        border.width: 1
        border.color: dim ? Theme.borderSubtle : Qt.rgba(tint.r, tint.g, tint.b, Theme.light ? 0.30 : 0.32)
        Text {
            anchors.centerIn: parent
            text: parent.letters
            color: parent.dim ? Theme.textDim : (Theme.light ? Qt.darker(parent.tint, 1.35) : Qt.lighter(parent.tint, 1.35))
            font.family: Theme.brand
            font.pixelSize: parent.letters.length > 1 ? 13 : 15
            font.weight: Font.DemiBold
            font.letterSpacing: 0.2
        }
    }
    component FooterAction: Rectangle {
        id: action
        property string icon: ""
        property string label: ""
        property string keys: ""
        signal clicked()
        ToolTip.visible: keys.length > 0 && actionArea.containsMouse
        ToolTip.delay: 600
        ToolTip.text: keys
        implicitHeight: 32
        implicitWidth: actionRow.implicitWidth + 20
        radius: 8
        color: actionArea.containsPress ? Theme.active : (actionArea.containsMouse ? Theme.hover : "transparent")
        Behavior on color { ColorAnimation { duration: Theme.motionFast } }
        Row {
            id: actionRow
            anchors.centerIn: parent
            spacing: 7
            Icon { anchors.verticalCenter: parent.verticalCenter; name: action.icon; size: 15; color: actionArea.containsMouse ? Theme.text : Theme.textSecondary }
            Text {
                anchors.verticalCenter: parent.verticalCenter
                text: action.label
                color: Theme.text
                font.family: Theme.sans
                font.pixelSize: 13
            }
        }
        MouseArea {
            id: actionArea
            anchors.fill: parent
            hoverEnabled: true
            cursorShape: Qt.PointingHandCursor
            onClicked: action.clicked()
        }
        scale: actionArea.containsPress ? 0.97 : 1
        Behavior on scale { NumberAnimation { duration: Theme.motionFast } }
    }
    component LocationBox: Rectangle {
        id: box
        property string path: ""
        signal changeRequested()
        implicitHeight: 46
        radius: 12
        color: Theme.input
        border.width: 1
        border.color: boxArea.containsMouse ? Theme.border : Theme.borderSubtle
        Icon { id: boxIcon; anchors.left: parent.left; anchors.leftMargin: 14; anchors.verticalCenter: parent.verticalCenter; name: "folder"; size: 18; color: Theme.textDim }
        Text {
            anchors.left: boxIcon.right
            anchors.leftMargin: 10
            anchors.right: changeChip.left
            anchors.rightMargin: 10
            anchors.verticalCenter: parent.verticalCenter
            text: box.path.length > 0 ? box.path : Format.tr(ipc.strings, "ChooseAFolder", "Choose a folder")
            color: box.path.length > 0 ? Theme.text : Theme.textDim
            elide: Text.ElideMiddle
            font.family: Theme.sans
            font.pixelSize: 14
        }
        MouseArea {
            id: boxArea
            anchors.fill: parent
            hoverEnabled: true
            cursorShape: Qt.PointingHandCursor
            onClicked: box.changeRequested()
        }
        ChipButton {
            id: changeChip
            anchors.right: parent.right
            anchors.rightMargin: 8
            anchors.verticalCenter: parent.verticalCenter
            text: Format.tr(ipc.strings, "Change", "Change…")
            onClicked: box.changeRequested()
        }
    }
    component FormLabel: Text {
        color: Theme.textSecondary
        font.family: Theme.sans
        font.pixelSize: 13
        font.weight: Font.Medium
    }
    component ErrorBox: Rectangle {
        property string message: ""
        visible: message.length > 0
        implicitHeight: errText.implicitHeight + 22
        radius: 10
        color: Theme.dangerSoft
        border.width: 1
        border.color: Qt.rgba(0.96, 0.25, 0.37, 0.28)
        Icon { id: errIcon; x: 12; y: 11; name: "alert-circle"; size: 15; color: Theme.danger }
        Text {
            id: errText
            anchors.left: errIcon.right
            anchors.leftMargin: 9
            anchors.right: parent.right
            anchors.rightMargin: 12
            y: 11
            text: parent.message
            color: Theme.danger
            wrapMode: Text.Wrap
            font.family: Theme.sans
            font.pixelSize: 13
        }
    }
    component FormHeader: Item {
        id: fh
        property string title: ""
        property string subtitle: ""
        property bool canGoBack: true
        signal backRequested()
        implicitHeight: 56
        IconButton {
            id: backButton
            anchors.left: parent.left
            anchors.leftMargin: 12
            anchors.verticalCenter: parent.verticalCenter
            icon: "arrow-left"
            iconSize: 17
            opacity: fh.canGoBack ? 1 : 0.4
            tip: Format.tr(ipc.strings, "Back", "Back")
            onClicked: if (fh.canGoBack) fh.backRequested()
        }
        Column {
            anchors.left: backButton.right
            anchors.leftMargin: 8
            anchors.verticalCenter: parent.verticalCenter
            spacing: 1
            Text { text: fh.title; color: Theme.text; font.family: Theme.sans; font.pixelSize: 15; font.weight: Font.DemiBold }
            Text { text: fh.subtitle; visible: text.length > 0; color: Theme.textDim; font.family: Theme.sans; font.pixelSize: 12 }
        }
        Kbd { anchors.right: parent.right; anchors.rightMargin: 18; anchors.verticalCenter: parent.verticalCenter; label: "Esc" }
    }

    // ---- Views ------------------------------------------------------------------------------

    contentItem: Item {
        id: root
        clip: true
        Keys.onEscapePressed: picker.back()

        // The list: search, recent projects, repositories found on this computer.
        Item {
            id: listView
            width: root.width
            height: root.height
            readonly property bool current: picker.view === "list"
            opacity: current ? 1 : 0
            x: current ? 0 : -36
            visible: opacity > 0.01
            enabled: current
            Behavior on opacity { NumberAnimation { duration: Theme.motionBase; easing.type: Theme.easeOut } }
            Behavior on x { NumberAnimation { duration: Theme.motionSlow; easing.type: Theme.easeEmphasis } }

            Item {
                id: searchBar
                width: parent.width
                height: 56
                Icon { anchors.left: parent.left; anchors.leftMargin: 18; anchors.verticalCenter: parent.verticalCenter; name: "search"; size: 18; color: Theme.textDim }
                TextField {
                    id: search
                    anchors.fill: parent
                    anchors.leftMargin: 46
                    anchors.rightMargin: 64
                    background: null
                    color: Theme.text
                    placeholderText: picker.t("ProjectSearchHint", "Find a project, or paste a git URL to clone…")
                    placeholderTextColor: Theme.textDim
                    selectionColor: Theme.accent
                    selectedTextColor: "white"
                    font.family: Theme.sans
                    font.pixelSize: 16
                    verticalAlignment: TextInput.AlignVCenter
                    onTextChanged: picker.selected = 0
                    Keys.onUpPressed: picker.move(-1)
                    Keys.onDownPressed: picker.move(1)
                    Keys.onTabPressed: picker.move(1)
                    Keys.onBacktabPressed: picker.move(-1)
                    Keys.onReturnPressed: picker.activate(picker.pick)
                    Keys.onEnterPressed: picker.activate(picker.pick)
                    // The picker's own shortcuts win over the window's while it is open.
                    Keys.onShortcutOverride: (event) => {
                        if ((event.modifiers & Qt.ControlModifier) && (event.key === Qt.Key_O || event.key === Qt.Key_N || event.key === Qt.Key_G))
                            event.accepted = true
                    }
                    Keys.onPressed: (event) => {
                        if (!(event.modifiers & Qt.ControlModifier)) return
                        if (event.key === Qt.Key_O) { picker.browse(); event.accepted = true }
                        else if (event.key === Qt.Key_N) { picker.show("new"); event.accepted = true }
                        else if (event.key === Qt.Key_G) { picker.show("clone"); event.accepted = true }
                    }
                }
                Kbd { anchors.right: parent.right; anchors.rightMargin: 18; anchors.verticalCenter: parent.verticalCenter; label: "Esc" }
            }
            Rectangle { id: searchRule; anchors.top: searchBar.bottom; width: parent.width; height: 1; color: Theme.borderSubtle }

            ListView {
                id: list
                SmoothWheel { flickable: list }
                anchors.top: searchRule.bottom
                anchors.bottom: footer.top
                anchors.left: parent.left
                anchors.right: parent.right
                anchors.margins: 6
                clip: true
                model: picker.rows
                boundsBehavior: Flickable.StopAtBounds
                ScrollBar.vertical: ScrollBar { policy: ScrollBar.AsNeeded; width: 6 }

                delegate: Item {
                    id: row
                    required property var modelData
                    required property int index
                    readonly property string kind: modelData.kind
                    readonly property bool item: kind === "project" || kind === "repo" || kind === "action"
                    readonly property bool current: item && picker.pick !== null && picker.pick.id === modelData.id
                    width: ListView.view.width
                    height: kind === "label" ? (index === 0 ? 30 : 38) : (kind === "note" ? 44 : 56)

                    // Section heading
                    RowLayout {
                        visible: row.kind === "label"
                        anchors.left: parent.left
                        anchors.right: parent.right
                        anchors.bottom: parent.bottom
                        anchors.leftMargin: 12
                        anchors.rightMargin: 6
                        anchors.bottomMargin: 4
                        spacing: 8
                        SectionText { text: row.modelData.label || "" }
                        Spinner { visible: row.modelData.suggest === true && ipc.suggestionsLoading }
                        Item { Layout.fillWidth: true }
                        IconButton {
                            visible: row.modelData.suggest === true && !ipc.suggestionsLoading
                            implicitWidth: 24
                            implicitHeight: 24
                            icon: "refresh-cw"
                            iconSize: 12
                            tip: picker.t("ScanAgain", "Look again")
                            onClicked: ipc.suggestProjects(true)
                        }
                    }

                    // Nothing found
                    Text {
                        visible: row.kind === "note"
                        anchors.left: parent.left
                        anchors.right: parent.right
                        anchors.leftMargin: 12
                        anchors.rightMargin: 12
                        anchors.verticalCenter: parent.verticalCenter
                        text: row.modelData.label || ""
                        elide: Text.ElideRight
                        color: Theme.textDim
                        font.family: Theme.sans
                        font.pixelSize: 13
                    }

                    // Still looking
                    Row {
                        visible: row.kind === "skeleton"
                        anchors.left: parent.left
                        anchors.leftMargin: 12
                        anchors.verticalCenter: parent.verticalCenter
                        spacing: 12
                        SequentialAnimation on opacity {
                            running: row.kind === "skeleton" && !Theme.reduceMotion
                            loops: Animation.Infinite
                            NumberAnimation { from: 1; to: 0.45; duration: 700; easing.type: Easing.InOutSine }
                            NumberAnimation { from: 0.45; to: 1; duration: 700; easing.type: Easing.InOutSine }
                        }
                        Rectangle { width: 36; height: 36; radius: 10; color: Theme.hover }
                        Column {
                            anchors.verticalCenter: parent.verticalCenter
                            spacing: 7
                            Rectangle { width: row.index % 2 ? 120 : 150; height: 9; radius: 4.5; color: Theme.active }
                            Rectangle { width: row.index % 2 ? 260 : 220; height: 8; radius: 4; color: Theme.hover }
                        }
                    }

                    // A project, a repository, or an action
                    Rectangle {
                        visible: row.item
                        anchors.fill: parent
                        radius: 10
                        color: row.current ? Theme.active : (rowArea.containsMouse ? Theme.hover : "transparent")
                        Behavior on color { ColorAnimation { duration: Theme.motionFast } }
                        Rectangle {
                            anchors.left: parent.left
                            anchors.verticalCenter: parent.verticalCenter
                            width: 3
                            height: row.current ? 22 : 0
                            radius: 1.5
                            color: Theme.accent
                            Behavior on height { NumberAnimation { duration: Theme.motionFast; easing.type: Theme.easeOut } }
                        }
                        RowLayout {
                            anchors.fill: parent
                            anchors.leftMargin: 12
                            anchors.rightMargin: 12
                            spacing: 12

                            Item {
                                implicitWidth: 36
                                implicitHeight: 36
                                FolderAvatar {
                                    visible: row.kind !== "action"
                                    anchors.fill: parent
                                    letters: picker.initials(row.modelData.name)
                                    tint: picker.tone(row.modelData.name)
                                    dim: row.modelData.missing === true
                                }
                                Rectangle {
                                    visible: row.kind === "action"
                                    anchors.fill: parent
                                    radius: 10
                                    color: Theme.accentSoft
                                    Icon { anchors.centerIn: parent; name: row.modelData.icon || "plus"; size: 17; color: Theme.accentSecondary }
                                }
                                // Missing folders get a small warning on their initial.
                                Rectangle {
                                    visible: row.modelData.missing === true
                                    anchors.right: parent.right
                                    anchors.bottom: parent.bottom
                                    anchors.margins: -3
                                    width: 16
                                    height: 16
                                    radius: 8
                                    color: Theme.raised
                                    Icon { anchors.centerIn: parent; name: "alert-triangle"; size: 11; color: Theme.warning }
                                }
                            }

                            ColumnLayout {
                                Layout.fillWidth: true
                                spacing: 3
                                RowLayout {
                                    id: nameRow
                                    Layout.fillWidth: true
                                    spacing: 8
                                    Text {
                                        Layout.maximumWidth: Math.max(80, row.width * 0.42)
                                        text: row.modelData.name || ""
                                        elide: Text.ElideRight
                                        color: row.modelData.missing === true ? Theme.textSecondary : Theme.text
                                        font.family: Theme.sans
                                        font.pixelSize: 14
                                        font.weight: Font.Medium
                                    }
                                    BranchChip { branch: row.modelData.branch || "" }
                                    Tag {
                                        visible: row.modelData.current === true
                                        text: picker.t("CurrentProject", "Current")
                                        accent: true
                                    }
                                    Item { Layout.fillWidth: true }
                                }
                                Text {
                                    Layout.fillWidth: true
                                    text: row.kind === "action" ? (row.modelData.detail || "")
                                          : (row.modelData.missing === true ? picker.t("FolderMissingAt", "Not found at {path}", { path: row.modelData.path })
                                                                           : (row.modelData.path || ""))
                                    elide: Text.ElideMiddle
                                    color: row.modelData.missing === true ? Theme.warning : Theme.textDim
                                    font.family: Theme.sans
                                    font.pixelSize: 12
                                }
                            }

                            // Right side: when it was last used, or what Enter will do on the selected row.
                            Item {
                                implicitWidth: Math.max(rightHint.implicitWidth, rightTime.implicitWidth)
                                implicitHeight: 24
                                Text {
                                    id: rightTime
                                    anchors.right: parent.right
                                    anchors.verticalCenter: parent.verticalCenter
                                    opacity: row.current ? 0 : 1
                                    text: row.kind === "action" ? "" : Format.relTime(row.modelData.time)
                                    color: Theme.textDim
                                    font.family: Theme.sans
                                    font.pixelSize: 12
                                    Behavior on opacity { NumberAnimation { duration: Theme.motionFast } }
                                }
                                Row {
                                    id: rightHint
                                    anchors.right: parent.right
                                    anchors.verticalCenter: parent.verticalCenter
                                    spacing: 6
                                    opacity: row.current ? 1 : 0
                                    Behavior on opacity { NumberAnimation { duration: Theme.motionFast } }
                                    Text {
                                        anchors.verticalCenter: parent.verticalCenter
                                        text: row.kind === "action" ? picker.t("SetUpClone", "Set up")
                                              : row.modelData.missing === true ? picker.t("LocateFolder", "Locate folder…")
                                              : row.kind === "repo" ? picker.t("AddAndOpen", "Add and open")
                                              : picker.t("NewChatHere", "New chat here")
                                        color: Theme.textSecondary
                                        font.family: Theme.sans
                                        font.pixelSize: 12
                                    }
                                    Kbd { anchors.verticalCenter: parent.verticalCenter; label: "↵" }
                                }
                            }
                        }
                        MouseArea {
                            id: rowArea
                            anchors.fill: parent
                            hoverEnabled: true
                            cursorShape: Qt.PointingHandCursor
                            onEntered: picker.selectId(row.modelData.id)
                            onClicked: picker.activate(row.modelData)
                        }
                    }
                }

                // Nothing at all yet, or nothing matches.
                Column {
                    visible: picker.picks.length === 0 && !ipc.suggestionsLoading
                    anchors.centerIn: parent
                    width: Math.min(360, parent.width - 48)
                    spacing: 10
                    Rectangle {
                        anchors.horizontalCenter: parent.horizontalCenter
                        width: 52
                        height: 52
                        radius: 16
                        color: Theme.accentSoft
                        Icon { anchors.centerIn: parent; name: picker.query.length > 0 ? "search" : "folder-plus"; size: 24; color: Theme.accentSecondary }
                    }
                    Text {
                        width: parent.width
                        horizontalAlignment: Text.AlignHCenter
                        text: picker.query.length > 0 ? picker.t("NoProjectMatch", "No project matches “{q}”", { q: picker.query })
                                                      : picker.t("NoProjectsYet", "No projects yet")
                        wrapMode: Text.Wrap
                        color: Theme.text
                        font.family: Theme.sans
                        font.pixelSize: 15
                        font.weight: Font.DemiBold
                    }
                    Text {
                        width: parent.width
                        horizontalAlignment: Text.AlignHCenter
                        text: picker.query.length > 0 ? picker.t("NoProjectMatchHelp", "Browse for the folder, or paste a git URL to clone it.")
                                                      : picker.t("NoProjectsHelp2", "Open a folder you already have, start a new one, or clone a repository.")
                        wrapMode: Text.Wrap
                        color: Theme.textSecondary
                        font.family: Theme.sans
                        font.pixelSize: 13
                    }
                }
            }

            // The list runs on below: fade it out under the footer instead of cutting a row.
            Rectangle {
                anchors.left: list.left
                anchors.right: list.right
                anchors.bottom: list.bottom
                height: 28
                visible: !list.atYEnd
                gradient: Gradient {
                    GradientStop { position: 0; color: Qt.rgba(Theme.raised.r, Theme.raised.g, Theme.raised.b, 0) }
                    GradientStop { position: 1; color: Theme.raised }
                }
            }
            Rectangle {
                id: footer
                anchors.bottom: parent.bottom
                width: parent.width
                height: 52
                color: "transparent"
                Rectangle { width: parent.width; height: 1; color: Theme.borderSubtle }
                Row {
                    anchors.left: parent.left
                    anchors.leftMargin: 8
                    anchors.verticalCenter: parent.verticalCenter
                    spacing: 2
                    FooterAction { icon: "folder"; label: picker.t("Browse", "Browse…"); keys: "Ctrl+O"; onClicked: picker.browse() }
                    FooterAction { icon: "folder-plus"; label: picker.t("NewFolder", "New folder…"); keys: "Ctrl+N"; onClicked: picker.show("new") }
                    FooterAction { icon: "download-cloud"; label: picker.t("CloneRepo", "Clone…"); keys: "Ctrl+G"; onClicked: picker.show("clone") }
                }
                Row {
                    anchors.right: parent.right
                    anchors.rightMargin: 16
                    anchors.verticalCenter: parent.verticalCenter
                    spacing: 5
                    visible: footer.width > 600
                    Kbd { anchors.verticalCenter: parent.verticalCenter; label: "↑" }
                    Kbd { anchors.verticalCenter: parent.verticalCenter; label: "↓" }
                    Text { anchors.verticalCenter: parent.verticalCenter; text: picker.t("ToMove", "move"); color: Theme.textDim; font.family: Theme.sans; font.pixelSize: 12; rightPadding: 6 }
                    Kbd { anchors.verticalCenter: parent.verticalCenter; label: "↵" }
                    Text { anchors.verticalCenter: parent.verticalCenter; text: picker.t("ToOpen", "open"); color: Theme.textDim; font.family: Theme.sans; font.pixelSize: 12 }
                }
            }
        }

        // New folder: a name and a place, then it opens as a project.
        Item {
            id: newView
            width: root.width
            height: root.height
            readonly property bool current: picker.view === "new"
            opacity: current ? 1 : 0
            x: current ? 0 : 36
            visible: opacity > 0.01
            enabled: current
            Behavior on opacity { NumberAnimation { duration: Theme.motionBase; easing.type: Theme.easeOut } }
            Behavior on x { NumberAnimation { duration: Theme.motionSlow; easing.type: Theme.easeEmphasis } }

            FormHeader {
                id: newHeader
                width: parent.width
                title: picker.t("NewProjectFolder", "New project folder")
                subtitle: picker.t("NewProjectFolderHelp", "Start something from scratch")
                onBackRequested: picker.back()
            }
            Rectangle { id: newRule; anchors.top: newHeader.bottom; width: parent.width; height: 1; color: Theme.borderSubtle }

            ColumnLayout {
                id: newForm
                anchors.top: newRule.bottom
                anchors.left: parent.left
                anchors.right: parent.right
                anchors.margins: 24
                spacing: 8

                FormLabel { text: picker.t("FolderName", "Name") }
                Field {
                    id: newName
                    Layout.fillWidth: true
                    icon: "edit-2"
                    placeholder: "my-new-project"
                    onAccepted: picker.createFolder()
                    onEdited: picker.newError = ""
                    Keys.onEscapePressed: picker.back()
                }
                FormLabel { Layout.topMargin: 10; text: picker.t("Location", "Location") }
                LocationBox {
                    Layout.fillWidth: true
                    path: picker.newParent
                    onChangeRequested: picker.chooseParent("new")
                }
                RowLayout {
                    Layout.fillWidth: true
                    Layout.topMargin: 12
                    spacing: 12
                    ColumnLayout {
                        Layout.fillWidth: true
                        spacing: 2
                        Text { Layout.fillWidth: true; text: picker.t("InitGit", "Make it a git repository"); color: Theme.text; font.family: Theme.sans; font.pixelSize: 14 }
                        Text { Layout.fillWidth: true; wrapMode: Text.Wrap; text: picker.t("InitGitHelp", "Runs git init, so changes can be tracked from the first edit."); color: Theme.textDim; font.family: Theme.sans; font.pixelSize: 12 }
                    }
                    Toggle { checked: picker.newGit; onToggled: (value) => picker.newGit = value }
                }
                // Where it will end up, spelled out.
                Rectangle {
                    Layout.fillWidth: true
                    Layout.topMargin: 12
                    implicitHeight: 38
                    radius: 10
                    color: Theme.hover
                    visible: newName.text.trim().length > 0
                    Row {
                        anchors.left: parent.left
                        anchors.right: parent.right
                        anchors.leftMargin: 12
                        anchors.rightMargin: 12
                        anchors.verticalCenter: parent.verticalCenter
                        spacing: 8
                        Icon { anchors.verticalCenter: parent.verticalCenter; name: "folder-plus"; size: 14; color: Theme.textDim }
                        Text {
                            anchors.verticalCenter: parent.verticalCenter
                            width: parent.width - 22
                            text: picker.t("WillCreate", "Creates {path}", { path: picker.joinPath(picker.newParent, newName.text.trim()) })
                            elide: Text.ElideMiddle
                            color: Theme.textSecondary
                            font.family: Theme.sans
                            font.pixelSize: 13
                        }
                    }
                }
                ErrorBox {
                    Layout.fillWidth: true
                    Layout.topMargin: 8
                    message: picker.newError.length > 0 ? picker.newError : picker.nameProblem(newName.text) && newName.text.length > 0 ? picker.nameProblem(newName.text) : ""
                }
            }

            Rectangle {
                anchors.bottom: parent.bottom
                width: parent.width
                height: 61
                color: "transparent"
                Rectangle { width: parent.width; height: 1; color: Theme.borderSubtle }
                Row {
                    anchors.right: parent.right
                    anchors.rightMargin: 16
                    anchors.verticalCenter: parent.verticalCenter
                    spacing: 8
                    GhostButton { text: picker.t("Back", "Back"); onClicked: picker.back() }
                    AccentButton {
                        implicitHeight: 36
                        leftPadding: 18
                        rightPadding: 18
                        text: picker.newBusy ? picker.t("Creating", "Creating…") : picker.t("CreateAndOpen", "Create and open")
                        enabled: !picker.newBusy && newName.text.trim().length > 0 && picker.newParent.length > 0
                        onClicked: picker.createFolder()
                    }
                }
            }
        }

        // Clone: an address and a place; git's progress shows while it works.
        Item {
            id: cloneView
            width: root.width
            height: root.height
            readonly property bool current: picker.view === "clone"
            opacity: current ? 1 : 0
            x: current ? 0 : 36
            visible: opacity > 0.01
            enabled: current
            Behavior on opacity { NumberAnimation { duration: Theme.motionBase; easing.type: Theme.easeOut } }
            Behavior on x { NumberAnimation { duration: Theme.motionSlow; easing.type: Theme.easeEmphasis } }

            FormHeader {
                id: cloneHeader
                width: parent.width
                title: picker.t("CloneRepository", "Clone a repository")
                subtitle: picker.t("CloneRepositoryHelp", "From GitHub, GitLab or any git server")
                canGoBack: !picker.cloning
                onBackRequested: picker.back()
            }
            Rectangle { id: cloneRule; anchors.top: cloneHeader.bottom; width: parent.width; height: 1; color: Theme.borderSubtle }

            ColumnLayout {
                id: cloneForm
                anchors.top: cloneRule.bottom
                anchors.left: parent.left
                anchors.right: parent.right
                anchors.margins: 24
                spacing: 8
                enabled: !picker.cloning

                FormLabel { text: picker.t("RepoUrl", "Repository") }
                Field {
                    id: cloneUrl
                    Layout.fillWidth: true
                    icon: "link"
                    placeholder: "https://github.com/owner/repo.git  ·  owner/repo"
                    onAccepted: picker.startClone()
                    onTextChanged: if (!picker.cloneNameEdited) cloneName.text = picker.repoName(text)
                    Keys.onEscapePressed: picker.back()
                }
                RowLayout {
                    Layout.fillWidth: true
                    Layout.topMargin: 10
                    spacing: 12
                    ColumnLayout {
                        Layout.fillWidth: true
                        Layout.preferredWidth: 3
                        spacing: 8
                        FormLabel { text: picker.t("Location", "Location") }
                        LocationBox {
                            Layout.fillWidth: true
                            path: picker.cloneParent
                            onChangeRequested: picker.chooseParent("clone")
                        }
                    }
                    ColumnLayout {
                        Layout.fillWidth: true
                        Layout.preferredWidth: 2
                        spacing: 8
                        FormLabel { text: picker.t("FolderName", "Name") }
                        Field {
                            id: cloneName
                            Layout.fillWidth: true
                            icon: "folder"
                            placeholder: "repo"
                            onEdited: picker.cloneNameEdited = text.length > 0
                            onAccepted: picker.startClone()
                            Keys.onEscapePressed: picker.back()
                        }
                    }
                }
            }

            // Progress, or what went wrong.
            Rectangle {
                id: progressCard
                anchors.top: cloneForm.bottom
                anchors.topMargin: 16
                anchors.left: parent.left
                anchors.right: parent.right
                anchors.leftMargin: 24
                anchors.rightMargin: 24
                readonly property bool showing: picker.cloning || picker.cloneError.length > 0 || picker.clone.done === true
                readonly property real targetHeight: progressBody.implicitHeight + 28
                height: showing ? targetHeight : 0
                opacity: showing ? 1 : 0
                visible: opacity > 0.01
                radius: 12
                color: picker.cloneError.length > 0 ? Theme.dangerSoft : Theme.card
                border.width: 1
                border.color: picker.cloneError.length > 0 ? Qt.rgba(0.96, 0.25, 0.37, 0.28) : Theme.borderSubtle
                Behavior on opacity { NumberAnimation { duration: Theme.motionBase } }
                Behavior on height { NumberAnimation { duration: Theme.motionBase; easing.type: Theme.easeEmphasis } }
                clip: true

                ColumnLayout {
                    id: progressBody
                    anchors.left: parent.left
                    anchors.right: parent.right
                    anchors.top: parent.top
                    anchors.margins: 14
                    spacing: 10

                    RowLayout {
                        Layout.fillWidth: true
                        spacing: 10
                        Spinner { visible: picker.cloning; size: 15; color: Theme.accentSecondary }
                        Icon { visible: picker.cloneError.length > 0; name: "alert-circle"; size: 16; color: Theme.danger }
                        Icon { visible: picker.clone.done === true; name: "check-circle"; size: 16; color: Theme.success }
                        Text {
                            Layout.fillWidth: true
                            text: picker.cloneError.length > 0 ? picker.t("CloneFailed", "The clone didn't finish")
                                  : picker.clone.done === true ? picker.t("CloneDone", "Cloned. Opening…")
                                  : (picker.clone.phase || picker.t("CloneConnecting", "Connecting…"))
                            color: picker.cloneError.length > 0 ? Theme.danger : Theme.text
                            font.family: Theme.sans
                            font.pixelSize: 14
                            font.weight: Font.Medium
                            elide: Text.ElideRight
                        }
                        Text {
                            visible: picker.cloning
                            // This step's own percent, as git counts it; the bar shows the whole clone.
                            text: (picker.clone.percent >= 0 ? picker.clone.percent : Math.round((picker.clone.overall || 0) * 100)) + "%"
                            color: Theme.textSecondary
                            font.family: Theme.sans
                            font.pixelSize: 13
                            font.features: { "tnum": 1 }
                        }
                    }
                    Rectangle {
                        visible: picker.cloneError.length === 0
                        Layout.fillWidth: true
                        implicitHeight: 4
                        radius: 2
                        color: Theme.border
                        Rectangle {
                            height: parent.height
                            radius: 2
                            width: parent.width * Math.max(0.02, picker.clone.overall || 0)
                            color: picker.clone.done === true ? Theme.success : Theme.accent
                            Behavior on width { NumberAnimation { duration: 260; easing.type: Easing.OutCubic } }
                        }
                    }
                    Text {
                        Layout.fillWidth: true
                        visible: text.length > 0
                        text: picker.cloneError.length > 0 ? picker.cloneError : (picker.clone.line || "")
                        wrapMode: picker.cloneError.length > 0 ? Text.Wrap : Text.NoWrap
                        elide: picker.cloneError.length > 0 ? Text.ElideNone : Text.ElideRight
                        maximumLineCount: 5
                        color: picker.cloneError.length > 0 ? Theme.danger : Theme.textDim
                        font.family: Theme.mono
                        font.pixelSize: 12
                    }
                }
            }

            Rectangle {
                anchors.bottom: parent.bottom
                width: parent.width
                height: 61
                color: "transparent"
                Rectangle { width: parent.width; height: 1; color: Theme.borderSubtle }
                Text {
                    anchors.left: parent.left
                    anchors.leftMargin: 24
                    anchors.right: cloneButtons.left
                    anchors.rightMargin: 12
                    anchors.verticalCenter: parent.verticalCenter
                    text: picker.cloning ? picker.t("CloneKeepsGoing", "You can close this; the clone keeps going and opens when it is done.")
                                         : (cloneName.text.trim().length > 0 && picker.cloneParent.length > 0
                                            ? picker.t("WillCloneInto", "Into {path}", { path: picker.joinPath(picker.cloneParent, cloneName.text.trim()) }) : "")
                    elide: Text.ElideMiddle
                    color: Theme.textDim
                    font.family: Theme.sans
                    font.pixelSize: 12
                }
                Row {
                    id: cloneButtons
                    anchors.right: parent.right
                    anchors.rightMargin: 16
                    anchors.verticalCenter: parent.verticalCenter
                    spacing: 8
                    GhostButton {
                        text: picker.cloning ? picker.t("StopClone", "Stop") : picker.t("Back", "Back")
                        danger: picker.cloning
                        onClicked: picker.cloning ? ipc.cancelClone() : picker.back()
                    }
                    GhostButton {
                        visible: picker.cloning
                        text: picker.t("Hide", "Hide")
                        onClicked: picker.close()
                    }
                    AccentButton {
                        visible: !picker.cloning
                        implicitHeight: 36
                        leftPadding: 18
                        rightPadding: 18
                        text: picker.cloneError.length > 0 ? picker.t("TryAgain", "Try again") : picker.t("CloneAndOpen", "Clone and open")
                        enabled: cloneUrl.text.trim().length > 0 && picker.cloneParent.length > 0 && picker.clone.done !== true
                        onClicked: picker.startClone()
                    }
                }
            }
        }
    }
}
