import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

// One tab in the browser panel's strip: favicon (or a spinner while it loads), title, close.
// The tab in front joins the toolbar below it, like a desktop browser.
Item {
    id: tab
    property string tabId: ""
    property string title: ""
    property string url: ""
    property string favicon: ""
    property bool current: false
    property bool loading: false
    property bool closable: true
    // Serika is driving this tab right now.
    property bool agent: false
    // Hide the divider before the next tab (it is current or hovered).
    property bool nextHighlighted: false
    readonly property bool hovered: area.containsMouse || closeArea.containsMouse
    signal activated()
    signal closeRequested()

    function host(u) {
        const m = (u || "").match(/^[a-z]+:\/\/([^\/?#]+)/i)
        return m ? m[1].replace(/^www\./, "") : (u || "")
    }
    readonly property string label: (!url || url === "about:blank") ? Format.tr(ipc.strings, "NewTab", "New tab") : (title || host(url))
    readonly property bool local: /^https?:\/\/(localhost|127\.|\[::1\]|[^\/]*\.localhost)/i.test(url || "")

    implicitHeight: 34

    // Grows in from nothing when it opens.
    opacity: 0
    Component.onCompleted: opacity = 1
    Behavior on opacity { NumberAnimation { duration: Theme.motionBase; easing.type: Theme.easeOut } }

    Rectangle {
        id: shape
        anchors.fill: parent
        anchors.bottomMargin: tab.current ? 0 : 4
        topLeftRadius: 9
        topRightRadius: 9
        bottomLeftRadius: tab.current ? 0 : 9
        bottomRightRadius: tab.current ? 0 : 9
        color: tab.current ? Theme.card : (tab.hovered ? Theme.hover : "transparent")
        Behavior on color { ColorAnimation { duration: Theme.motionFast } }
        // The agent's tab carries a thin accent line on top.
        Rectangle {
            visible: tab.agent
            anchors.top: parent.top
            anchors.horizontalCenter: parent.horizontalCenter
            width: parent.width - 18
            height: 2
            radius: 1
            color: Theme.accent
        }
    }
    // Divider between two quiet tabs.
    Rectangle {
        visible: !tab.current && !tab.hovered && !tab.nextHighlighted
        anchors.right: parent.right
        anchors.verticalCenter: shape.verticalCenter
        width: 1
        height: 14
        color: Theme.border
    }

    RowLayout {
        anchors.fill: shape
        anchors.leftMargin: 10
        anchors.rightMargin: 5
        spacing: 7
        Item {
            Layout.preferredWidth: 16
            Layout.preferredHeight: 16
            // Spinner while the page loads.
            Rectangle {
                id: spinner
                anchors.centerIn: parent
                visible: tab.loading
                width: 13
                height: 13
                radius: 6.5
                color: "transparent"
                border.width: 2
                border.color: Qt.rgba(Theme.accent.r, Theme.accent.g, Theme.accent.b, 0.25)
                Rectangle {
                    width: 4
                    height: 4
                    radius: 2
                    color: Theme.accentSecondary
                    x: parent.width / 2 - 2
                    y: -1
                }
                RotationAnimator on rotation { running: spinner.visible; from: 0; to: 360; duration: 800; loops: Animation.Infinite }
            }
            Image {
                id: icon
                anchors.fill: parent
                visible: !tab.loading && status === Image.Ready
                source: /^(https?|data):/.test(tab.favicon || "") ? tab.favicon : ""
                sourceSize: Qt.size(32, 32)
                smooth: true
                mipmap: true
                asynchronous: true
            }
            Icon {
                anchors.centerIn: parent
                visible: !tab.loading && !icon.visible
                name: tab.local ? "terminal" : "globe"
                size: 14
                color: tab.current ? Theme.textSecondary : Theme.textDim
            }
        }
        Text {
            Layout.fillWidth: true
            text: tab.label
            elide: Text.ElideRight
            color: tab.current ? Theme.text : Theme.textSecondary
            font.family: Theme.sans
            font.pixelSize: 12
            font.weight: tab.current ? Font.Medium : Font.Normal
        }
        Rectangle {
            id: closeButton
            Layout.preferredWidth: 20
            Layout.preferredHeight: 20
            radius: 6
            visible: tab.closable
            opacity: tab.current || tab.hovered ? 1 : 0
            color: closeArea.containsMouse ? Theme.active : "transparent"
            Behavior on opacity { NumberAnimation { duration: Theme.motionFast } }
            Icon { anchors.centerIn: parent; name: "x"; size: 12; color: closeArea.containsMouse ? Theme.text : Theme.textSecondary }
            MouseArea {
                id: closeArea
                anchors.fill: parent
                hoverEnabled: true
                enabled: closeButton.opacity > 0
                cursorShape: Qt.PointingHandCursor
                onClicked: tab.closeRequested()
            }
        }
    }
    MouseArea {
        id: area
        anchors.fill: shape
        z: -1
        hoverEnabled: true
        acceptedButtons: Qt.LeftButton | Qt.MiddleButton
        onPressed: (mouse) => { if (mouse.button === Qt.LeftButton) tab.activated() }
        onClicked: (mouse) => { if (mouse.button === Qt.MiddleButton && tab.closable) tab.closeRequested() }
    }
    ToolTip.visible: area.containsMouse && (tab.url || "").length > 0 && tab.url !== "about:blank"
    ToolTip.delay: 800
    ToolTip.text: (tab.title ? tab.title + "\n" : "") + tab.url
}
