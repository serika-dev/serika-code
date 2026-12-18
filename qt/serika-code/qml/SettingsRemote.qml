import QtQuick
import QtQuick.Layouts

// Settings › Remote: watch and drive chats on this PC from serika.dev (a browser, a phone).
// The app connects out to serika.dev as you; nothing on this PC opens to the network.
ColumnLayout {
    id: section
    spacing: 24
    readonly property var dict: ipc.strings
    function t(key, fallback) { return Format.tr(dict, key, fallback) }
    readonly property var remote: ipc.remote || ({})
    readonly property bool enabled: remote.enabled === true
    readonly property string state: remote.state || "off"
    readonly property int viewers: remote.viewers || 0
    readonly property int sharedCount: (remote.shared || []).length
    readonly property color stateColor: state === "connected" ? Theme.success
                                       : state === "connecting" ? Theme.warning
                                       : state === "off" ? Theme.textDim : Theme.danger
    readonly property string stateText: {
        switch (state) {
        case "connected":
            return viewers > 0
                   ? section.t("RemoteWatching", "Connected. %1 watching from serika.dev.").arg(viewers)
                   : section.t("RemoteConnected", "Connected to serika.dev.")
        case "connecting": return section.t("RemoteConnecting", "Connecting to serika.dev…")
        case "offline": return remote.error || section.t("RemoteOffline", "Offline. Trying again…")
        case "signedOut": return remote.error || section.t("RemoteSignedOut", "Sign in to serika.dev to use remote access.")
        default: return section.t("RemoteOff", "Off.")
        }
    }

    SettingsCard {
        title: section.t("RemoteSection", "Remote sessions")
        description: section.t("RemoteSectionHelp", "Follow and answer chats running on this PC from serika.dev on another computer or your phone, signed in to the same account. This PC connects out to serika.dev; no port is opened.")
        SettingRow {
            heading: section.t("RemoteEnable", "Allow remote access from serika.dev")
            help: section.stateText
            Toggle {
                objectName: "remoteEnable"
                checked: section.enabled
                onToggled: (v) => ipc.configureRemote({ enabled: v })
            }
        }
        SettingRow {
            heading: section.t("RemoteShareAll", "Share new chats automatically")
            help: section.t("RemoteShareAllHelp", "Every chat that runs is shared. Without this, share a chat from its menu. Shared chats show a Shared tag.")
            Toggle {
                enabled: section.enabled
                checked: section.remote.shareAll === true
                onToggled: (v) => ipc.configureRemote({ shareAll: v })
            }
        }
        SettingRow {
            heading: section.t("RemoteAllowStart", "Let serika.dev start chats on this PC")
            help: section.t("RemoteAllowStartHelp", "Start a chat, or continue a serika.dev conversation, in a project folder this app already knows.")
            Toggle {
                enabled: section.enabled
                checked: section.remote.allowStart === true
                onToggled: (v) => ipc.configureRemote({ allowStart: v })
            }
        }
        SettingRow {
            heading: section.t("RemoteName", "Name of this PC")
            help: section.t("RemoteNameHelp", "How serika.dev lists this PC.")
            stacked: true
            PathField {
                width: parent.width
                value: section.remote.customName || ""
                placeholder: section.remote.deviceName || ""
                onCommitted: (text) => ipc.configureRemote({ deviceName: text })
            }
        }
    }

    SettingsCard {
        title: section.t("RemoteRules", "What the web can do")
        description: section.t("RemoteRulesHelp", "Only for shared chats: read them, send messages, answer approvals and stop them. Serika Pilot can be stopped and its steps approved, but letting Serika control this computer the first time is only allowed here. Screenshots and the browser stay on this PC.")
        SettingRow {
            heading: section.t("RemoteSharedNow", "Shared chats")
            help: section.sharedCount === 1 ? section.t("RemoteSharedOne", "1 chat is shared.")
                                            : section.t("RemoteSharedMany", "%1 chats are shared.").arg(section.sharedCount)
            Rectangle {
                width: 10; height: 10; radius: 5
                color: section.stateColor
            }
        }
    }
}
