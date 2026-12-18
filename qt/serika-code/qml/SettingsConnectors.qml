import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

// Connectors: the user's apps as MCP servers. A gallery of ready connectors (most sign in in
// the browser), every server Serika knows with its tools and per-tool switches, custom
// servers (a local command or a remote address), and importing from other apps.
ColumnLayout {
    id: section
    spacing: 24
    readonly property var dict: ipc.strings
    function t(key, fallback) { return Format.tr(dict, key, fallback) }
    readonly property var servers: ipc.mcp.servers || []
    readonly property var catalog: ipc.mcp.catalog || []
    property string expanded: ""
    property string tokenFor: ""         // gallery id waiting for a pasted token
    property string editing: ""          // a Serika server whose JSON is being edited
    property string notice: ""
    property bool noticeError: false
    property var candidates: []
    property var picked: ({})
    property bool scanned: false
    property string customKind: "remote"
    property string customAuth: "oauth"
    property bool showAll: false
    readonly property var shownCatalog: showAll ? catalog : catalog.slice(0, 6)
    Component.onCompleted: ipc.mcpRefresh()

    function say(text, error) { section.notice = text || ""; section.noticeError = !!error }
    function added(id) {
        for (var i = 0; i < servers.length; ++i)
            if (servers[i].connector === id) return servers[i]
        return null
    }
    function sourceLabel(source) {
        return source === "Serika" ? section.t("ConnAdded", "Added in Serika") : source
    }
    function riskLabel(risk) {
        return risk === "read" ? section.t("ConnReads", "Reads")
             : risk === "destructive" ? section.t("ConnDeletes", "Deletes · always asks")
             : section.t("ConnWrites", "Writes · asks")
    }
    function stateColor(s) {
        if (!s.enabled) return Theme.textDim
        return s.state === "ready" ? Theme.success
             : s.state === "auth" ? Theme.warning
             : s.state === "error" ? Theme.danger
             : s.state === "connecting" ? Theme.accent : Theme.textDim
    }
    function stateLine(s) {
        if (!s.enabled) return section.t("ConnOff", "Off")
        if (s.auth === "signing-in") return section.t("ConnSigningIn", "Waiting for you to finish signing in in your browser…")
        if (s.state === "auth") return section.t("ConnNeedsSignIn", "Sign in to use it")
        if (s.state === "error") return s.error || section.t("ConnFailed", "Could not connect")
        if (s.state === "connecting") return section.t("ConnConnecting", "Connecting…")
        if (s.state === "ready") {
            var tools = s.tools || []
            var line = tools.length + " " + section.t("ConnToolsCount", "tools")
            if ((s.toolsOff || 0) > 0) line += " · " + s.toolsOff + " " + section.t("ConnToolsOff", "off")
            if ((s.signedInTo || "").length > 0) line += " · " + section.t("ConnSignedInTo", "signed in to") + " " + s.signedInTo.replace(/^https?:\/\//, "")
            else if (s.auth === "token") line += " · " + section.t("ConnTokenSaved", "token in your credential store")
            return line
        }
        return section.t("ConnIdle", "Connects on the next message") + "  ·  " + (s.target || "")
    }
    function initial(text) { return (text || "?").charAt(0).toUpperCase() }

    Connections {
        target: ipc
        function onConnectorEvent(event) {
            if (event.kind === "error") section.say(event.name ? event.name + ": " + event.message : event.message, true)
            else if (event.kind === "auth") section.say(section.t("ConnBrowser", "Finish signing in to {name} in your browser. Serika Code keeps the token in your system's credential store.").replace("{name}", event.name), false)
            else if (event.kind === "signedIn") section.say(section.t("ConnSignedIn", "{name} is connected.").replace("{name}", event.name), false)
            else if (event.kind === "imports") { section.candidates = event.candidates || []; section.picked = ({}); section.scanned = true }
            else if (event.kind === "done") {
                if ((event.imported || []).length > 0) { section.say(section.t("ConnImported", "Imported") + ": " + event.imported.join(", "), false); section.candidates = []; section.scanned = false }
                if (event.focus) section.expanded = event.focus
            }
        }
    }

    // Status of the last action
    Rectangle {
        visible: section.notice.length > 0
        Layout.fillWidth: true
        implicitHeight: noticeRow.implicitHeight + 20
        radius: 10
        color: section.noticeError ? Theme.dangerSoft : Theme.accentSoft
        border.width: 1
        border.color: Theme.borderSubtle
        RowLayout {
            id: noticeRow
            anchors.fill: parent
            anchors.margins: 10
            spacing: 10
            Icon { name: section.noticeError ? "alert-circle" : "info"; size: 15; color: section.noticeError ? Theme.danger : Theme.accentSecondary }
            Text {
                Layout.fillWidth: true
                text: section.notice
                wrapMode: Text.Wrap
                color: section.noticeError ? Theme.danger : Theme.text
                font.family: Theme.sans
                font.pixelSize: 13
            }
            IconButton { icon: "x"; iconSize: 13; implicitWidth: 24; implicitHeight: 24; onClicked: section.say("", false) }
        }
    }

    // ------------------------------------------------------------ gallery
    SettingsCard {
        title: section.t("ConnGallery", "Connect your apps")
        description: section.t("ConnGalleryHelp", "Give Serika your apps as tools, in Serika's own chats and in Claude Code and Codex. Most sign in in your browser; tokens stay in your system's credential store and are never shown again.")

        GridLayout {
            id: gallery
            Layout.fillWidth: true
            Layout.margins: 12
            columns: width > 620 ? 3 : 2
            columnSpacing: 10
            rowSpacing: 10
            Repeater {
                model: section.shownCatalog
                delegate: Rectangle {
                    id: tile
                    required property var modelData
                    readonly property var server: section.added(modelData.id)
                    readonly property bool asking: section.tokenFor === modelData.id
                    Layout.fillWidth: true
                    Layout.preferredWidth: 1
                    Layout.columnSpan: asking ? gallery.columns : 1
                    implicitHeight: tileColumn.implicitHeight + 24
                    radius: 12
                    color: tileArea.containsMouse ? Theme.hover : Theme.input
                    border.width: 1
                    border.color: Theme.borderSubtle
                    MouseArea { id: tileArea; anchors.fill: parent; hoverEnabled: true; acceptedButtons: Qt.NoButton }
                    ColumnLayout {
                        id: tileColumn
                        anchors.fill: parent
                        anchors.margins: 12
                        spacing: 8
                        RowLayout {
                            Layout.fillWidth: true
                            spacing: 10
                            Rectangle {
                                Layout.preferredWidth: 30
                                Layout.preferredHeight: 30
                                radius: 8
                                color: tile.modelData.color || Theme.accent
                                border.width: 1
                                border.color: Theme.borderSubtle
                                Text {
                                    anchors.centerIn: parent
                                    text: section.initial(tile.modelData.name)
                                    color: tile.modelData.id === "hugging-face" ? "#1f1f1f" : "white"
                                    font.family: Theme.brand
                                    font.pixelSize: 15
                                    font.weight: Font.DemiBold
                                }
                            }
                            ColumnLayout {
                                Layout.fillWidth: true
                                spacing: 1
                                Text { Layout.fillWidth: true; text: tile.modelData.name; elide: Text.ElideRight; color: Theme.text; font.family: Theme.sans; font.pixelSize: 13; font.weight: Font.Medium }
                                Text { Layout.fillWidth: true; text: tile.modelData.category || ""; elide: Text.ElideRight; color: Theme.textDim; font.family: Theme.sans; font.pixelSize: 11 }
                            }
                        }
                        Text {
                            Layout.fillWidth: true
                            Layout.preferredHeight: 32
                            text: tile.modelData.description || ""
                            wrapMode: Text.Wrap
                            maximumLineCount: 2
                            elide: Text.ElideRight
                            color: Theme.textSecondary
                            font.family: Theme.sans
                            font.pixelSize: 12
                        }
                        RowLayout {
                            visible: !tile.asking
                            spacing: 8
                            ChipButton {
                                visible: !tile.server
                                primary: true
                                text: section.t("ConnConnect", "Connect")
                                iconName: tile.modelData.auth === "oauth" ? "link" : "key"
                                onClicked: {
                                    if (tile.modelData.auth !== "oauth") { section.tokenFor = tile.modelData.id; tokenField.text = ""; secretField.text = "" }
                                    else { section.say("", false); ipc.connectorAdd(tile.modelData.id, "") }
                                }
                            }
                            Tag {
                                visible: !!tile.server
                                accent: true
                                text: tile.server ? (tile.server.state === "ready" ? section.t("ConnConnected", "Connected") : (tile.server.state === "auth" ? section.t("ConnNeedsSignInShort", "Needs sign-in") : section.t("ConnAddedShort", "Added"))) : ""
                            }
                            ChipButton {
                                visible: !!tile.server
                                text: section.t("ConnManage", "Manage")
                                onClicked: section.expanded = tile.server ? tile.server.name : ""
                            }
                        }
                        // A token connector (GitHub): paste the token here.
                        ColumnLayout {
                            visible: tile.asking
                            Layout.fillWidth: true
                            spacing: 8
                            Text {
                                Layout.fillWidth: true
                                text: tile.modelData.auth === "client"
                                      ? section.t("ConnClientHelp", "{name} signs in only apps registered with it. Create an OAuth client (a desktop app) in its developer console with the redirect address http://127.0.0.1:33418/callback, then paste its client ID and, if it has one, its secret. The secret stays in your system's credential store.").replace("{name}", tile.modelData.name)
                                      : section.t("ConnTokenHelp", "Paste a personal access token. Serika keeps it in your system's credential store.")
                                wrapMode: Text.Wrap
                                color: Theme.textSecondary
                                font.family: Theme.sans
                                font.pixelSize: 12
                            }
                            Field {
                                id: tokenField
                                Layout.fillWidth: true
                                icon: "key"
                                placeholder: tile.modelData.auth === "client" ? section.t("ConnClientIdShort", "Client ID") : section.t("ConnTokenPlaceholder", "Token")
                                secret: tile.modelData.auth !== "client"
                                onAccepted: tokenGo.clicked()
                            }
                            Field {
                                id: secretField
                                visible: tile.modelData.auth === "client"
                                Layout.fillWidth: true
                                icon: "lock"
                                secret: true
                                placeholder: section.t("ConnClientSecret", "Client secret (if it has one)")
                            }
                            RowLayout {
                                spacing: 8
                                ChipButton {
                                    id: tokenGo
                                    primary: true
                                    text: section.t("ConnConnect", "Connect")
                                    enabled: tokenField.text.trim().length > 0
                                    onClicked: {
                                        section.say("", false)
                                        if (tile.modelData.auth === "client") ipc.connectorAddClient(tile.modelData.id, tokenField.text.trim(), secretField.text.trim())
                                        else ipc.connectorAdd(tile.modelData.id, tokenField.text.trim())
                                        tokenField.text = ""; secretField.text = ""; section.tokenFor = ""
                                    }
                                }
                                ChipButton {
                                    visible: (tile.modelData.token_help || "").length > 0
                                    text: tile.modelData.auth === "client" ? section.t("ConnOpenConsole", "Open developer console") : section.t("ConnCreateToken", "Create a token")
                                    iconName: "external-link"
                                    onClicked: Qt.openUrlExternally(tile.modelData.token_help)
                                }
                                GhostButton { text: section.t("Cancel", "Cancel"); onClicked: { tokenField.text = ""; section.tokenFor = "" } }
                            }
                        }
                    }
                }
            }
        }
        ChipButton {
            visible: section.catalog.length > 6
            Layout.leftMargin: 12
            Layout.bottomMargin: 12
            text: section.showAll ? section.t("ConnFewer", "Show fewer") : section.t("ConnAll", "Show all {n}").replace("{n}", section.catalog.length)
            iconName: section.showAll ? "chevron-up" : "chevron-down"
            onClicked: section.showAll = !section.showAll
        }
    }

    // ------------------------------------------------------------ the user's connectors and servers
    SettingsCard {
        title: section.t("ConnYours", "Your connectors and servers")
        description: section.servers.length === 0
                     ? section.t("ConnNone", "Nothing connected yet. Pick an app above, add a server below, or import the ones you set up in other apps.")
                     : section.t("ConnYoursHelp", "Tools that only read run on their own. Tools that write or send ask first, as the chat's permission mode says; tools that delete always ask.")

        Repeater {
            model: section.servers
            delegate: ColumnLayout {
                id: row
                required property var modelData
                readonly property bool open: section.expanded === modelData.name
                readonly property bool remote: modelData.transport !== "stdio"
                Layout.fillWidth: true
                spacing: 0
                Rectangle {
                    Layout.fillWidth: true
                    implicitHeight: 58
                    radius: 10
                    color: rowArea.containsMouse ? Theme.hover : "transparent"
                    MouseArea {
                        id: rowArea
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onClicked: section.expanded = row.open ? "" : row.modelData.name
                    }
                    RowLayout {
                        anchors.fill: parent
                        anchors.leftMargin: 12
                        anchors.rightMargin: 8
                        spacing: 12
                        Rectangle {
                            Layout.preferredWidth: 32
                            Layout.preferredHeight: 32
                            radius: 9
                            color: (row.modelData.color || "").length > 0 ? row.modelData.color : Theme.accentSoft
                            border.width: 1
                            border.color: Theme.borderSubtle
                            Text {
                                visible: (row.modelData.color || "").length > 0
                                anchors.centerIn: parent
                                text: section.initial(row.modelData.title || row.modelData.name)
                                color: row.modelData.connector === "hugging-face" ? "#1f1f1f" : "white"
                                font.family: Theme.brand
                                font.pixelSize: 15
                                font.weight: Font.DemiBold
                            }
                            Icon {
                                visible: (row.modelData.color || "").length === 0
                                anchors.centerIn: parent
                                name: row.remote ? "globe" : "terminal"
                                size: 15
                                color: Theme.accentSecondary
                            }
                            Rectangle {
                                anchors.right: parent.right
                                anchors.bottom: parent.bottom
                                anchors.margins: -2
                                width: 10
                                height: 10
                                radius: 5
                                border.width: 2
                                border.color: Theme.card
                                color: section.stateColor(row.modelData)
                            }
                        }
                        ColumnLayout {
                            Layout.fillWidth: true
                            spacing: 2
                            RowLayout {
                                spacing: 8
                                Text { text: row.modelData.title || row.modelData.name; color: Theme.text; font.family: Theme.sans; font.pixelSize: 14; font.weight: Font.Medium }
                                Tag { text: section.sourceLabel(row.modelData.source || "") }
                            }
                            Text {
                                Layout.fillWidth: true
                                text: section.stateLine(row.modelData)
                                elide: Text.ElideRight
                                color: row.modelData.enabled && row.modelData.state === "error" ? Theme.danger
                                     : (row.modelData.enabled && row.modelData.state === "auth" ? Theme.warning : Theme.textDim)
                                font.family: Theme.sans
                                font.pixelSize: 12
                            }
                        }
                        ChipButton {
                            visible: row.remote && row.modelData.enabled && row.modelData.state === "auth" && row.modelData.auth !== "signing-in"
                            primary: true
                            text: section.t("ConnSignIn", "Sign in")
                            iconName: "external-link"
                            onClicked: { section.say("", false); ipc.connectorSignIn(row.modelData.name) }
                        }
                        IconButton {
                            visible: row.modelData.enabled
                            icon: "refresh-cw"
                            iconSize: 14
                            tip: section.t("ConnReconnect", "Reconnect")
                            onClicked: ipc.mcpConnect(row.modelData.name)
                        }
                        Toggle {
                            checked: !!row.modelData.enabled
                            onToggled: (v) => ipc.mcpToggle(row.modelData.name, v)
                        }
                        Icon {
                            name: "chevron-down"
                            size: 14
                            color: Theme.textDim
                            rotation: row.open ? 180 : 0
                            Behavior on rotation { NumberAnimation { duration: Theme.motionFast } }
                        }
                    }
                }
                // Details: tools with switches, sign-in, edit and remove
                ColumnLayout {
                    visible: row.open
                    Layout.fillWidth: true
                    Layout.leftMargin: 56
                    Layout.rightMargin: 12
                    Layout.bottomMargin: 12
                    spacing: 6
                    Text {
                        Layout.fillWidth: true
                        text: (row.modelData.target || "") + ((row.modelData.protocol || "").length > 0 ? "  ·  MCP " + row.modelData.protocol : "")
                        elide: Text.ElideMiddle
                        color: Theme.textDim
                        font.family: Theme.mono
                        font.pixelSize: 11
                    }
                    Text {
                        visible: (row.modelData.tools || []).length === 0
                        Layout.fillWidth: true
                        text: row.modelData.state === "ready" ? section.t("ConnNoTools", "This server offers no tools.")
                                                               : section.t("ConnToolsLater", "Its tools appear here once it connects.")
                        color: Theme.textDim
                        font.family: Theme.sans
                        font.pixelSize: 12
                    }
                    Repeater {
                        model: row.modelData.tools || []
                        delegate: RowLayout {
                            required property var modelData
                            Layout.fillWidth: true
                            spacing: 10
                            Text {
                                Layout.preferredWidth: 190
                                text: modelData.name
                                elide: Text.ElideRight
                                color: modelData.enabled === false ? Theme.textDim : Theme.text
                                font.family: Theme.mono
                                font.pixelSize: 12
                            }
                            Text {
                                Layout.fillWidth: true
                                text: (modelData.description || "").split("\n")[0]
                                elide: Text.ElideRight
                                color: Theme.textDim
                                font.family: Theme.sans
                                font.pixelSize: 12
                            }
                            Tag {
                                text: section.riskLabel(modelData.risk || "write")
                                accent: modelData.risk === "read"
                            }
                            Toggle {
                                checked: modelData.enabled !== false
                                onToggled: (v) => ipc.connectorToggleTool(row.modelData.name, modelData.name, v)
                            }
                        }
                    }
                    RowLayout {
                        Layout.topMargin: 6
                        spacing: 8
                        ChipButton {
                            visible: row.modelData.auth === "oauth"
                            text: section.t("ConnSignOut", "Sign out")
                            iconName: "log-out"
                            onClicked: ipc.connectorSignOut(row.modelData.name)
                        }
                        ChipButton {
                            visible: row.remote && row.modelData.auth !== "token" && row.modelData.state !== "auth" && row.modelData.auth !== "oauth"
                            text: section.t("ConnSignInAnyway", "Sign in with OAuth")
                            iconName: "lock"
                            onClicked: ipc.connectorSignIn(row.modelData.name)
                        }
                        ChipButton {
                            visible: row.modelData.auth === "token" && row.modelData.editable
                            text: section.t("ConnReplaceToken", "Replace token")
                            iconName: "key"
                            onClicked: { replaceField.text = ""; replaceRow.visible = true }
                        }
                        ChipButton {
                            visible: row.modelData.editable
                            text: section.t("ConnEditJson", "Edit JSON")
                            iconName: "edit-2"
                            onClicked: { section.editing = row.modelData.name; editorBody.text = JSON.stringify(row.modelData.definition || {}, null, 2) }
                        }
                        ChipButton {
                            visible: row.modelData.editable
                            danger: true
                            text: section.t("Remove", "Remove")
                            iconName: "trash-2"
                            onClicked: ipc.mcpRemove(row.modelData.name)
                        }
                        Text {
                            visible: !row.modelData.editable
                            text: section.t("ConnImportedNote", "Set up in {app}. Change it there, or import it to edit it here.").replace("{app}", row.modelData.source || "")
                            color: Theme.textDim
                            font.family: Theme.sans
                            font.pixelSize: 12
                        }
                    }
                    RowLayout {
                        id: replaceRow
                        visible: false
                        Layout.fillWidth: true
                        spacing: 8
                        Field { id: replaceField; Layout.fillWidth: true; icon: "key"; secret: true; placeholder: section.t("ConnNewToken", "New token") }
                        ChipButton {
                            primary: true
                            text: section.t("Save", "Save")
                            enabled: replaceField.text.trim().length > 0
                            onClicked: { ipc.connectorSetToken(row.modelData.name, replaceField.text.trim()); replaceField.text = ""; replaceRow.visible = false }
                        }
                    }
                }
            }
        }

        // JSON editor for Serika's own servers
        ColumnLayout {
            visible: section.editing.length > 0
            Layout.fillWidth: true
            Layout.margins: 12
            spacing: 8
            Text { text: section.editing; color: Theme.text; font.family: Theme.sans; font.pixelSize: 13; font.weight: Font.Medium }
            Rectangle {
                Layout.fillWidth: true
                Layout.preferredHeight: 150
                radius: 10
                color: Theme.input
                border.width: 1
                border.color: editorBody.activeFocus ? Theme.accent : Theme.border
                Flickable {
                    id: editorFlick
                    anchors.fill: parent
                    anchors.margins: 8
                    clip: true
                    contentWidth: editorBody.implicitWidth
                    contentHeight: editorBody.implicitHeight
                    TextArea.flickable: TextArea {
                        id: editorBody
                        background: null
                        color: Theme.text
                        font.family: Theme.mono
                        font.pixelSize: 12
                        selectByMouse: true
                        wrapMode: TextEdit.NoWrap
                    }
                }
            }
            RowLayout {
                spacing: 8
                AccentButton {
                    text: section.t("Save", "Save")
                    onClicked: { ipc.mcpSave(section.editing, editorBody.text); section.expanded = section.editing; section.editing = "" }
                }
                GhostButton { text: section.t("Cancel", "Cancel"); onClicked: section.editing = "" }
            }
        }
    }

    // ------------------------------------------------------------ custom server
    SettingsCard {
        title: section.t("ConnCustom", "Add a custom MCP server")
        description: section.t("ConnCustomHelp", "A remote server by its address, signing in with OAuth or a header, or a command that runs on this computer.")

        ColumnLayout {
            Layout.fillWidth: true
            Layout.margins: 12
            spacing: 10
            Segmented {
                options: [{ value: "remote", label: section.t("ConnRemote", "Remote address"), icon: "globe" },
                          { value: "stdio", label: section.t("ConnLocal", "Local command"), icon: "terminal" }]
                value: section.customKind
                onPicked: (v) => section.customKind = v
            }
            Field { id: customName; Layout.fillWidth: true; icon: "server"; placeholder: section.t("ConnName", "Name, e.g. docs") }
            Field {
                id: customUrl
                visible: section.customKind === "remote"
                Layout.fillWidth: true
                icon: "link"
                placeholder: "https://example.com/mcp"
            }
            RowLayout {
                visible: section.customKind === "remote"
                spacing: 10
                Text { text: section.t("ConnSignInWith", "Sign in with"); color: Theme.textSecondary; font.family: Theme.sans; font.pixelSize: 13 }
                Segmented {
                    options: [{ value: "oauth", label: "OAuth" }, { value: "header", label: section.t("ConnHeader", "Header") }, { value: "none", label: section.t("ConnNoAuth", "Nothing") }]
                    value: section.customAuth
                    onPicked: (v) => section.customAuth = v
                }
            }
            RowLayout {
                visible: section.customKind === "remote" && section.customAuth === "header"
                Layout.fillWidth: true
                spacing: 8
                Field { id: customHeader; Layout.preferredWidth: 200; icon: "type"; placeholder: "Authorization" }
                Field { id: customValue; Layout.fillWidth: true; icon: "key"; secret: true; placeholder: section.t("ConnHeaderValue", "Value (kept in the credential store)") }
            }
            Field {
                id: customClient
                visible: section.customKind === "remote" && section.customAuth === "oauth"
                Layout.fillWidth: true
                icon: "user"
                placeholder: section.t("ConnClientId", "Client ID (only if the service gave you one)")
            }
            Field {
                id: customCommand
                visible: section.customKind === "stdio"
                Layout.fillWidth: true
                icon: "terminal"
                placeholder: "npx -y @modelcontextprotocol/server-filesystem ."
            }
            Rectangle {
                visible: section.customKind === "stdio"
                Layout.fillWidth: true
                Layout.preferredHeight: 70
                radius: 12
                color: Theme.input
                border.width: 1
                border.color: customEnv.activeFocus ? Theme.accent : Theme.border
                TextArea {
                    id: customEnv
                    anchors.fill: parent
                    anchors.margins: 4
                    background: null
                    color: Theme.text
                    placeholderText: section.t("ConnEnv", "Environment, one KEY=value per line (optional)")
                    placeholderTextColor: Theme.textDim
                    font.family: Theme.mono
                    font.pixelSize: 12
                    wrapMode: TextEdit.NoWrap
                }
            }
            AccentButton {
                text: section.t("ConnAddServer", "Add server")
                enabled: customName.text.trim().length > 0 && (section.customKind === "remote" ? customUrl.text.trim().length > 0 : customCommand.text.trim().length > 0)
                onClicked: {
                    section.say("", false)
                    ipc.connectorAddCustom({ name: customName.text.trim(), kind: section.customKind, url: customUrl.text.trim(),
                                             auth: section.customAuth, header: customHeader.text.trim(), value: customValue.text,
                                             clientId: customClient.text.trim(), command: customCommand.text.trim(), env: customEnv.text })
                    customName.text = ""; customUrl.text = ""; customValue.text = ""; customCommand.text = ""; customEnv.text = ""; customClient.text = ""
                }
            }
        }
    }

    // ------------------------------------------------------------ import
    SettingsCard {
        title: section.t("ConnImport", "Import from other apps")
        description: section.t("ConnImportHelp", "Copy MCP servers you set up in Claude Desktop, Claude Code, Cursor, VS Code, Windsurf or Codex. You pick which; nothing is imported until you do.")

        SettingRow {
            heading: section.scanned ? (section.candidates.length + " " + section.t("ConnFound", "found")) : section.t("ConnLook", "Look for servers")
            help: section.scanned && section.candidates.length === 0 ? section.t("ConnFoundNone", "No servers found in those apps.") : section.t("ConnLookHelp", "Reads their configuration files on this computer.")
            ChipButton {
                text: section.scanned ? section.t("ConnRescan", "Look again") : section.t("ConnScan", "Find servers")
                iconName: "search"
                onClicked: ipc.connectorImportScan()
            }
        }
        Repeater {
            model: section.candidates
            delegate: Rectangle {
                id: cand
                required property var modelData
                readonly property bool chosen: !!section.picked[modelData.key]
                Layout.fillWidth: true
                Layout.leftMargin: 12
                Layout.rightMargin: 12
                implicitHeight: 52
                radius: 10
                color: candArea.containsMouse ? Theme.hover : "transparent"
                MouseArea {
                    id: candArea
                    anchors.fill: parent
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    onClicked: { var p = Object.assign({}, section.picked); p[cand.modelData.key] = !cand.chosen; section.picked = p }
                }
                RowLayout {
                    anchors.fill: parent
                    anchors.leftMargin: 10
                    anchors.rightMargin: 10
                    spacing: 12
                    Rectangle {
                        Layout.preferredWidth: 18
                        Layout.preferredHeight: 18
                        radius: 5
                        color: cand.chosen ? Theme.accent : "transparent"
                        border.width: cand.chosen ? 0 : 1
                        border.color: Theme.border
                        Icon { anchors.centerIn: parent; visible: cand.chosen; name: "check"; size: 12; color: "white" }
                    }
                    ColumnLayout {
                        Layout.fillWidth: true
                        spacing: 1
                        RowLayout {
                            spacing: 8
                            Text { text: cand.modelData.name; color: Theme.text; font.family: Theme.sans; font.pixelSize: 13; font.weight: Font.Medium }
                            Tag { text: cand.modelData.source }
                            Tag { visible: !!cand.modelData.exists; text: section.t("ConnExists", "name taken: imports as a copy") }
                        }
                        Text {
                            Layout.fillWidth: true
                            text: (cand.modelData.note || "").length > 0 ? cand.modelData.note : cand.modelData.target
                            elide: Text.ElideMiddle
                            color: Theme.textDim
                            font.family: (cand.modelData.note || "").length > 0 ? Theme.sans : Theme.mono
                            font.pixelSize: 11
                        }
                    }
                }
            }
        }
        RowLayout {
            visible: section.candidates.length > 0
            Layout.margins: 12
            spacing: 8
            AccentButton {
                readonly property var keys: Object.keys(section.picked).filter(function (k) { return section.picked[k] })
                text: section.t("ConnImportPicked", "Import selected") + (keys.length > 0 ? " (" + keys.length + ")" : "")
                enabled: keys.length > 0
                onClicked: ipc.connectorImport(keys)
            }
            GhostButton { text: section.t("Cancel", "Cancel"); onClicked: { section.candidates = []; section.scanned = false } }
        }
    }

    // ------------------------------------------------------------ protocol
    SettingsCard {
        title: section.t("McpProtocol", "Protocol")
        description: section.t("McpProtocolHelp", "Speaks the latest revision ({v}) and falls back to 2025-11-25, 2025-06-18, 2025-03-26 and 2024-11-05 for older servers, over stdio, Streamable HTTP or HTTP+SSE.").replace("{v}", ipc.mcp.latestVersion || "2026-07-28")
        SettingRow {
            heading: section.t("ConnForAgents", "In Claude Code and Codex")
            help: (ipc.mcp.ownEndpoint || "").length > 0
                  ? section.t("ConnForAgentsHelp", "Claude Code and Codex chats reach your connectors through Serika at") + " " + ipc.mcp.ownEndpoint
                  : section.t("McpOwnOff", "Not running. Restart Serika Code to start it.")
            Rectangle {
                width: 10
                height: 10
                radius: 5
                color: (ipc.mcp.ownEndpoint || "").length > 0 ? Theme.success : Theme.textDim
            }
        }
    }

    // Refresh while something is connecting or signing in, so the state moves on by itself.
    Timer {
        interval: 1500
        repeat: true
        running: section.visible && section.servers.some(function (s) { return s.state === "connecting" || s.auth === "signing-in" })
        onTriggered: ipc.mcpRefresh()
    }
}
