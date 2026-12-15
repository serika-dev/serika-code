import QtQuick

// Hosts Serika Pilot's overlay and control pill, and moves the Serika window out of the way
// while Pilot works on the same screen (it comes back when the task ends).
Item {
    id: layer
    required property var host
    property bool hidHost: false
    property int hostVisibility: Window.Windowed

    PilotOverlay { id: overlay }
    PilotPill { id: pill }

    function sameScreen() {
        return !layer.host.screen || pilot.screenName.length === 0 || layer.host.screen.name === pilot.screenName
    }
    function restore() {
        layer.hidHost = false
        if (layer.hostVisibility === Window.Maximized) layer.host.showMaximized()
        else if (layer.hostVisibility === Window.FullScreen) layer.host.showFullScreen()
        else layer.host.showNormal()
        layer.host.raise()
        layer.host.requestActivate()
    }

    Connections {
        target: pilot
        function onStateChanged() {
            if (pilot.demo) return
            const v = layer.host.visibility
            if (pilot.active && !layer.hidHost && v !== Window.Minimized && v !== Window.Hidden && layer.sameScreen()) {
                layer.hostVisibility = v
                layer.hidHost = true
                layer.host.showMinimized()
            } else if (!pilot.armed && layer.hidHost) {
                layer.restore()
            }
        }
    }
    // Another approval in the chat (a command to run, a file to delete) needs the window.
    Connections {
        target: ipc
        function onApprovalChanged() {
            if (layer.hidHost && ipc.approval && ipc.approval.id) layer.restore()
        }
    }

    // Screenshot harness: SERIKA_PILOT_SHOTS=<prefix> with SERIKA_PILOT_DEMO=<scene> saves the
    // overlay and the pill over a made-up desktop, then quits. The overlay is drawn at
    // SERIKA_PILOT_TIME ms into the scene (default: all drawn); SERIKA_PILOT_FRAMES="<end>,<step>"
    // also saves <prefix>-f0000.png, -f0001.png… for an animation.
    Timer {
        running: pilot.shotPrefix.length > 0
        interval: 2600
        onTriggered: {
            const frames = pilot.shotFrames.split(",").map(Number)
            if (frames.length === 2 && frames[0] > 0 && frames[1] > 0) {
                for (let t = 0, i = 0; t <= frames[0]; t += frames[1], ++i) {
                    overlay.now = pilot.demoBase + t
                    pilot.saveShot(overlay, pilot.shotPrefix + "-f" + String(i).padStart(4, "0") + ".png", true)
                }
            }
            overlay.now = overlay.frozenNow()
            pilot.saveShot(overlay, pilot.shotPrefix + "-overlay.png", true)
            pilot.saveShot(pill, pilot.shotPrefix + "-pill.png", true)
            Qt.quit()
        }
    }
}
