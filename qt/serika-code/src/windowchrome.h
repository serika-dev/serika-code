#pragma once

#include <QAbstractNativeEventFilter>
#include <QColor>
#include <QObject>
#include <QPointer>
#include <QUrl>

class QWindow;

// Keeps the window participating in the platform's window manager.
// On Windows the window is frameless and this keeps Aero Snap, Win+arrow, snap layouts on the
// maximize button, resize from the edges, and a drop shadow, without a stock title bar.
// On macOS the window keeps its native frame (traffic lights, resizing, full screen), with a
// transparent title bar in the app's background colour (windowchrome_mac.mm).
// On Linux the window is frameless and TitleBar.qml draws the controls.
class WindowChrome : public QObject, public QAbstractNativeEventFilter {
    Q_OBJECT
    Q_PROPERTY(bool active READ active CONSTANT)
    Q_PROPERTY(bool nativeTitleBar READ nativeTitleBar CONSTANT)
    Q_PROPERTY(QString hot READ hot NOTIFY hotChanged)

public:
    explicit WindowChrome(QObject *parent = nullptr);
    ~WindowChrome() override;

    bool active() const;
    // True where the system draws the title bar and window buttons (macOS). The QML then
    // leaves out TitleBar and the resize edges, and the window is not frameless.
    bool nativeTitleBar() const;
    QString hot() const { return m_hot; }

    void attach(QWindow *window);
    bool nativeEventFilter(const QByteArray &eventType, void *message, qintptr *result) override;

    // The app's background and light/dark mode, for the parts the system draws (macOS title bar).
    Q_INVOKABLE void setTheme(const QColor &background, bool dark);
    // Deliver a key press to the focused item, as if typed. The macOS Edit menu uses it, so
    // Copy and Paste from the menu do exactly what the shortcut does in that field.
    Q_INVOKABLE void sendKey(int key, int modifiers);
    // QDesktopServices handler for file: URLs on Linux (main.cpp): opens the path with a single
    // leading slash, as "file:///" + "/home/..." gives two.
    Q_INVOKABLE void openFileUrl(const QUrl &url);

signals:
    void hotChanged();

protected:
    bool eventFilter(QObject *watched, QEvent *event) override;

private:
    void scheduleApply();
    void applyFrame();
    void setHot(const QString &hot);

    QPointer<QWindow> m_window;
    QString m_hot;
    QColor m_background;
    bool m_dark = true;
    bool m_applyPending = false;
    bool m_applying = false;
    bool m_frameReady = false;
#ifdef Q_OS_WIN
    void *m_hwnd = nullptr;
#endif
};
