import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

// The `···` menu in the chat header.
Popover {
    id: menu
    signal exportRequested()
    signal inspectorRequested()
    signal shortcutsRequested()
    property bool inspectorOpen: false
    readonly property var dict: ipc.strings
    function t(key) { return Format.t(dict, key) }

    width: 256
    contentItem: ColumnLayout {
        spacing: 0
        MenuRow {
            icon: "code"
            label: menu.t("DiffsInspector")
            kbd: "Ctrl B"
            onTriggered: { menu.close(); menu.inspectorRequested() }
        }
        MenuRow {
            icon: "download"
            label: menu.t("ExportMarkdown")
            enabledRow: ipc.turns.count > 0
            onTriggered: { menu.close(); menu.exportRequested() }
        }
        // Remote sessions: share this chat to serika.dev (once remote access is on).
        MenuRow {
            readonly property bool shared: {
                for (let i = 0; i < ipc.sessions.length; ++i)
                    if (ipc.sessions[i].id === ipc.activeSession) return ipc.sessions[i].shared === true
                return false
            }
            visible: ipc.activeSession.length > 0 && (ipc.remote || {}).enabled === true
            icon: "radio"
            label: shared ? Format.tr(menu.dict, "Unshare", "Stop sharing to serika.dev")
                          : Format.tr(menu.dict, "ShareToWeb", "Share to serika.dev")
            onTriggered: { menu.close(); ipc.shareSession(ipc.activeSession, !shared) }
        }
        MenuDivider {}
        MenuRow {
            icon: "command"
            label: menu.t("KeyboardShortcuts")
            kbd: "Ctrl /"
            onTriggered: { menu.close(); menu.shortcutsRequested() }
        }
    }
}
