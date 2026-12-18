#pragma once

#include <QObject>
#include <QPointer>
#include <QString>

class IpcClient;
class QLocalServer;
class QWindow;

// "Keep running in the background" (Settings › Voice): closing the window hides it instead of
// quitting, so "Hey Serika", calls and spoken replies keep working. On Windows a tray icon (drawn
// with the Win32 shell API, so no Qt Widgets ship) brings the window back and has Quit; elsewhere
// the window is minimized. Starting Serika Code again shows the running one (a local socket).
// Exposed to QML as `keepAlive` (`background` is taken by Controls).
class BackgroundController : public QObject {
    Q_OBJECT
    Q_PROPERTY(bool enabled READ enabled NOTIFY enabledChanged)
    Q_PROPERTY(bool hidden READ hidden NOTIFY hiddenChanged)
    // The system tray icon exists on this system (Windows).
    Q_PROPERTY(bool trayAvailable READ trayAvailable CONSTANT)

public:
    explicit BackgroundController(IpcClient *ipc, QObject *parent = nullptr);
    ~BackgroundController() override;

    // Another Serika Code is already running in the background: ask it to show itself.
    static bool handOffToRunning();

    void attach(QWindow *window);
    bool enabled() const;
    bool hidden() const { return m_hidden; }
    bool trayAvailable() const;

    // The window's close button: true when it went to the background instead (QML then
    // refuses the close).
    Q_INVOKABLE bool closeToBackground();
    Q_INVOKABLE void show();
    Q_INVOKABLE void quit();
    // The tray tooltip, e.g. while the microphone waits for "Hey Serika".
    void setStatus(const QString &text);
    // Wake-word mode on or off from the tray menu.
    void setWakeChecked(bool on) { m_wake = on; }

signals:
    void enabledChanged();
    void hiddenChanged();
    void wakeToggled(bool on);

private:
    void sync();
    void listen();
    void trayAdd();
    void trayRemove();
    void trayTip();
#ifdef Q_OS_WIN
public:
    // Called from the tray window's message procedure.
    void trayEvent(unsigned int message);
    void trayRecreate();

private:
    void menu();
    void *m_hwnd = nullptr;
    bool m_trayShown = false;
    bool m_toldOnce = false;
#endif
    IpcClient *m_ipc;
    QPointer<QWindow> m_window;
    QLocalServer *m_server = nullptr;
    bool m_hidden = false;
    bool m_wake = false;
    QString m_status;
};
