import QtQuick
import Qt.labs.platform as Platform

// The macOS menu bar, loaded by Main.qml on macOS only. CMakeLists.txt adds this file to macOS
// builds alone, and it sits outside qml/ so the Windows and Linux packagers never see it.
// Qt moves the About, Settings and Quit items into the app menu ("Serika Code").
// The actions are signals; Main.qml carries them out.
Item {
    id: root

    signal aboutRequested()
    signal settingsRequested()
    signal newChatRequested()
    signal quitRequested()
    signal minimizeRequested()
    signal zoomRequested()
    signal fullScreenRequested()
    signal closeRequested()
    // Edit menu: the key the item stands for, delivered to the focused field.
    signal keyRequested(int key, int modifiers)

    Platform.MenuBar {
        window: root.Window.window

        Platform.Menu {
            title: qsTr("File")
            // No shortcut here: ⌘N is the app's own shortcut (and the project picker's), and a
            // menu shortcut would take it from them.
            Platform.MenuItem { text: qsTr("New Chat"); onTriggered: root.newChatRequested() }
            Platform.MenuItem {
                text: qsTr("About Serika Code")
                role: Platform.MenuItem.AboutRole
                onTriggered: root.aboutRequested()
            }
            Platform.MenuItem {
                text: qsTr("Settings…")
                role: Platform.MenuItem.PreferencesRole
                shortcut: StandardKey.Preferences
                onTriggered: root.settingsRequested()
            }
            Platform.MenuItem {
                text: qsTr("Quit Serika Code")
                role: Platform.MenuItem.QuitRole
                shortcut: StandardKey.Quit
                onTriggered: root.quitRequested()
            }
        }

        Platform.Menu {
            title: qsTr("Edit")
            Platform.MenuItem { text: qsTr("Undo"); shortcut: StandardKey.Undo; onTriggered: root.keyRequested(Qt.Key_Z, Qt.ControlModifier) }
            Platform.MenuItem { text: qsTr("Redo"); shortcut: StandardKey.Redo; onTriggered: root.keyRequested(Qt.Key_Z, Qt.ControlModifier | Qt.ShiftModifier) }
            Platform.MenuSeparator {}
            Platform.MenuItem { text: qsTr("Cut"); shortcut: StandardKey.Cut; onTriggered: root.keyRequested(Qt.Key_X, Qt.ControlModifier) }
            Platform.MenuItem { text: qsTr("Copy"); shortcut: StandardKey.Copy; onTriggered: root.keyRequested(Qt.Key_C, Qt.ControlModifier) }
            Platform.MenuItem { text: qsTr("Paste"); shortcut: StandardKey.Paste; onTriggered: root.keyRequested(Qt.Key_V, Qt.ControlModifier) }
            Platform.MenuItem { text: qsTr("Select All"); shortcut: StandardKey.SelectAll; onTriggered: root.keyRequested(Qt.Key_A, Qt.ControlModifier) }
        }

        Platform.Menu {
            title: qsTr("Window")
            Platform.MenuItem { text: qsTr("Minimize"); shortcut: "Ctrl+M"; onTriggered: root.minimizeRequested() }
            Platform.MenuItem { text: qsTr("Zoom"); onTriggered: root.zoomRequested() }
            Platform.MenuItem { text: qsTr("Toggle Full Screen"); shortcut: StandardKey.FullScreen; onTriggered: root.fullScreenRequested() }
            Platform.MenuSeparator {}
            Platform.MenuItem { text: qsTr("Close Window"); shortcut: StandardKey.Close; onTriggered: root.closeRequested() }
        }
    }
}
