#pragma once

#include <QObject>
#include <QPointer>
#include <QRect>
#include <QTimer>
#include <QVariantList>
#include <QVariantMap>

class IpcClient;
class QScreen;
class QWindow;

// Serika Pilot on the desktop side: follows the backend's `pilot` events and gives the overlay
// (glow, click rings, annotations, captions) and the control pill what they draw. Exposed to
// QML as `pilot`.
class PilotController : public QObject {
    Q_OBJECT
    Q_PROPERTY(bool armed READ armed NOTIFY stateChanged)
    Q_PROPERTY(bool active READ active NOTIFY stateChanged)
    Q_PROPERTY(bool paused READ paused NOTIFY stateChanged)
    Q_PROPERTY(QString pausedReason READ pausedReason NOTIFY stateChanged)
    // Who paused: "takeover" (the user moved the mouse), "user" (Pause) or "agent" (it handed over).
    Q_PROPERTY(QString pausedBy READ pausedBy NOTIFY stateChanged)
    // Drawings are on the screen. They stay after the run that drew them, until cleared.
    Q_PROPERTY(bool hasInk READ hasInk NOTIFY overlayChanged)
    Q_PROPERTY(QString status READ status NOTIFY stateChanged)
    Q_PROPERTY(QString label READ label NOTIFY stateChanged)
    Q_PROPERTY(QString mode READ mode NOTIFY stateChanged)
    Q_PROPERTY(double speed READ speed NOTIFY stateChanged)
    Q_PROPERTY(QVariantList issues READ issues NOTIFY stateChanged)
    Q_PROPERTY(bool overlaySupported READ overlaySupported NOTIFY stateChanged)
    // The pill is on screen: Pilot works, asks something, or just stopped.
    Q_PROPERTY(bool showing READ showing NOTIFY stateChanged)
    Q_PROPERTY(QVariantMap approval READ approval NOTIFY approvalChanged)
    // Annotations: display fractions, each with `t0` (epoch ms when it starts drawing) and a
    // `serial` that stays with it (its hand-drawn wobble is seeded from it).
    Q_PROPERTY(QVariantList items READ items NOTIFY overlayChanged)
    Q_PROPERTY(QString caption READ caption NOTIFY overlayChanged)
    // Captions over time: {t0, text}; the latest that has started shows.
    Q_PROPERTY(QVariantList captions READ captions NOTIFY overlayChanged)
    // {x, y (fractions of the display), action, label, serial}
    Q_PROPERTY(QVariantMap target READ target NOTIFY targetChanged)
    Q_PROPERTY(QString notice READ notice NOTIFY noticeChanged)
    // The overlay hides for a capture when the system cannot keep it out of screenshots.
    Q_PROPERTY(bool captureHidden READ captureHidden NOTIFY captureHiddenChanged)
    // Logical geometry of the screen Pilot controls, and its name.
    Q_PROPERTY(QRect screenRect READ screenRect NOTIFY screenChanged)
    Q_PROPERTY(QString screenName READ screenName NOTIFY screenChanged)
    Q_PROPERTY(bool demo READ demo CONSTANT)
    // Screenshot harness (SERIKA_PILOT_SHOTS): where to save the overlay and pill, then quit.
    Q_PROPERTY(QString shotPrefix READ shotPrefix CONSTANT)
    // Demo scenes start drawing at demoBase (epoch ms). The harness renders the overlay at
    // demoBase + shotTime (SERIKA_PILOT_TIME, ms; -1: when everything is drawn) and, with
    // SERIKA_PILOT_FRAMES="<end ms>,<step ms>", a frame sequence for an animation.
    Q_PROPERTY(double demoBase READ demoBase CONSTANT)
    Q_PROPERTY(double shotTime READ shotTime CONSTANT)
    Q_PROPERTY(QString shotFrames READ shotFrames CONSTANT)

public:
    explicit PilotController(IpcClient *ipc, QObject *parent = nullptr);

    bool armed() const { return m_state.value(QStringLiteral("armed")).toBool(); }
    bool active() const { return m_state.value(QStringLiteral("active")).toBool(); }
    bool paused() const { return m_state.value(QStringLiteral("paused")).toBool(); }
    QString pausedReason() const { return m_state.value(QStringLiteral("pausedReason")).toString(); }
    QString pausedBy() const { return m_state.value(QStringLiteral("pausedBy")).toString(); }
    bool hasInk() const { return !m_items.isEmpty() || !m_captions.isEmpty() || !m_caption.isEmpty(); }
    QString status() const { return m_status; }
    QString label() const { return m_state.value(QStringLiteral("label")).toString(); }
    QString mode() const { return m_state.value(QStringLiteral("mode")).toString(); }
    double speed() const { return m_speed; }
    QVariantList issues() const { return m_issues; }
    bool overlaySupported() const;
    bool showing() const;
    QVariantMap approval() const { return m_approvals.isEmpty() ? QVariantMap() : m_approvals.first().toMap(); }
    QVariantList items() const { return m_items; }
    QString caption() const { return m_caption; }
    QVariantList captions() const { return m_captions; }
    QVariantMap target() const { return m_target; }
    QString notice() const { return m_notice; }
    bool captureHidden() const { return m_captureHidden; }
    QRect screenRect() const;
    QString screenName() const;
    bool demo() const { return !m_demoScene.isEmpty(); }
    QString shotPrefix() const { return m_shotPrefix; }
    double demoBase() const { return double(m_demoBase); }
    double shotTime() const { return m_shotTime; }
    QString shotFrames() const { return m_shotFrames; }

    Q_INVOKABLE void stop();
    Q_INVOKABLE void resume();
    // Pause Pilot between steps; Resume hands control back.
    Q_INVOKABLE void pause();
    // Take Pilot's drawings off the screen.
    Q_INVOKABLE void clearDrawings();
    Q_INVOKABLE void setSpeed(double value);
    Q_INVOKABLE void sendNote(const QString &text);
    // Answer the approval on screen (consent, a review, a supervised action).
    Q_INVOKABLE void answer(bool allow);
    // Platform setup for Pilot's windows: kept out of screen captures where the system allows,
    // never activated by a click (except the pill while typing a note), above full-screen apps.
    Q_INVOKABLE bool prepareWindow(QObject *window, bool overlay);
    Q_INVOKABLE void setActivatable(QObject *window, bool on);
    Q_INVOKABLE void refresh();
    Q_INVOKABLE void requestPermissions();
    Q_INVOKABLE void openUrl(const QString &url);
    // Screenshot harness: save a window, over a made-up desktop when `backdrop` is set.
    Q_INVOKABLE bool saveShot(QObject *window, const QString &path, bool backdrop);

signals:
    void stateChanged();
    void approvalChanged();
    void overlayChanged();
    void targetChanged();
    void noticeChanged();
    void captureHiddenChanged();
    void screenChanged();

private:
    void onEvent(const QVariantMap &event);
    void applyState(const QVariantMap &state);
    void setNotice(const QString &text, int ms);
    void setDisplay(const QVariantMap &display);
    void clearOverlay();
    void loadDemo(const QString &scene);
    void showInk(const QVariantList &items, const QString &caption, const QVariantList &captions, bool append, qint64 base);
    QScreen *matchScreen() const;
    void syncChatScope();

    IpcClient *m_ipc;
    QVariantMap m_state;
    QString m_status;
    double m_speed = 1.0;
    QVariantList m_issues;
    QVariantList m_approvals;
    QVariantList m_items;
    QString m_caption;
    QVariantList m_captions;
    int m_inkSerial = 0;
    qint64 m_demoBase = 0;
    double m_shotTime = -1;
    QString m_shotFrames;
    QVariantMap m_target;
    int m_targetSerial = 0;
    QString m_notice;
    bool m_captureHidden = false;
    QVariantMap m_display;
    QPointer<QScreen> m_fallbackScreen;
    bool m_recentlyStopped = false;
    bool m_pauseNotice = false;
    bool m_excluded = true;
    int m_prepared = 0;
    QString m_demoScene;
    QString m_shotPrefix;
    QString m_pilotChat;
    QTimer m_noticeTimer;
    QTimer m_overlayTimer;
    QTimer m_stoppedTimer;
};
