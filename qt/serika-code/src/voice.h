#pragma once

#include <QElapsedTimer>
#include <QObject>
#include <QStringList>
#include <QTimer>
#include <QVariantList>
#include <QVariantMap>

class IpcClient;
class PilotController;
class SpeechController;

// Voice control on the desktop side: follows the backend's `voice` events (levels, partial
// text, finished phrases, instant commands), starts and stops listening (click, or hold the
// push-to-talk key), and sends what was said where it belongs: to Pilot (start a task, then
// redirect it), or into the message box. Exposed to QML as `voice`. The speech model runs in
// the backend (crates/serika-runtime/src/voice.rs); audio never reaches this process.
class VoiceController : public QObject {
    Q_OBJECT
    Q_PROPERTY(bool supported READ supported NOTIFY statusChanged)
    // The model in use: the one chosen in Settings, else the backend's default.
    Q_PROPERTY(QString model READ model NOTIFY statusChanged)
    // The chosen model (and the engine) are downloaded.
    Q_PROPERTY(bool ready READ ready NOTIFY statusChanged)
    Q_PROPERTY(QVariantMap status READ status NOTIFY statusChanged)
    Q_PROPERTY(QString installing READ installing NOTIFY downloadChanged)
    Q_PROPERTY(double downloadDone READ downloadDone NOTIFY downloadChanged)
    Q_PROPERTY(double downloadTotal READ downloadTotal NOTIFY downloadChanged)
    Q_PROPERTY(QString downloadError READ downloadError NOTIFY downloadChanged)
    Q_PROPERTY(bool listening READ listening NOTIFY stateChanged)
    Q_PROPERTY(bool loading READ loading NOTIFY stateChanged)
    Q_PROPERTY(bool speaking READ speaking NOTIFY levelChanged)
    Q_PROPERTY(double level READ level NOTIFY levelChanged)
    Q_PROPERTY(QString partial READ partial NOTIFY partialChanged)
    Q_PROPERTY(QString error READ error NOTIFY errorChanged)
    Q_PROPERTY(QString errorUrl READ errorUrl NOTIFY errorChanged)
    // The last instant command ("→ Right"), shown briefly in the Pilot pill.
    Q_PROPERTY(QString instantLabel READ instantLabel NOTIFY instantChanged)
    Q_PROPERTY(int instantSerial READ instantSerial NOTIFY instantChanged)
    // The pill is up for voice alone (game mode, or an instant command just fired).
    Q_PROPERTY(bool hud READ hud NOTIFY instantChanged)
    Q_PROPERTY(bool instantActive READ instantActive NOTIFY settingsChanged)
    Q_PROPERTY(bool gameMode READ gameMode NOTIFY settingsChanged)
    Q_PROPERTY(QString pttKey READ pttKey NOTIFY settingsChanged)
    Q_PROPERTY(QString pttLabel READ pttLabel NOTIFY settingsChanged)
    Q_PROPERTY(QVariantList devices READ devices NOTIFY devicesChanged)
    Q_PROPERTY(QVariantMap micTest READ micTest NOTIFY micTestChanged)
    Q_PROPERTY(bool testingMic READ testingMic NOTIFY micTestChanged)
    // A model download needs a yes first: the sheet shows this model and its size.
    Q_PROPERTY(QString askDownload READ askDownload NOTIFY askDownloadChanged)
    // "local" (speech recognised on this computer) or "fish" (a Fish Audio call: cloud audio).
    Q_PROPERTY(QString engine READ engine NOTIFY settingsChanged)
    // A Fish Audio call is on: the microphone streams to Fish Audio.
    Q_PROPERTY(bool calling READ calling NOTIFY stateChanged)
    // "Hey Serika" is on in Settings, and the microphone waits for it (on this computer).
    Q_PROPERTY(bool wakeEnabled READ wakeEnabled NOTIFY settingsChanged)
    Q_PROPERTY(bool wakeArmed READ wakeArmed NOTIFY stateChanged)

public:
    VoiceController(IpcClient *ipc, PilotController *pilot, QObject *parent = nullptr);

    bool supported() const { return m_status.value(QStringLiteral("supported"), true).toBool(); }
    QString model() const;
    bool ready() const;
    QVariantMap status() const { return m_status; }
    QString installing() const { return m_installing; }
    double downloadDone() const { return m_done; }
    double downloadTotal() const { return m_total; }
    QString downloadError() const { return m_downloadError; }
    // Listening for you: started by you, or woken by "Hey Serika". Waiting for the wake
    // phrase does not count (that is wakeArmed).
    bool listening() const { return m_listening && (!m_wakeSession || m_awake); }
    bool loading() const { return m_loading; }
    bool speaking() const { return m_speaking; }
    double level() const { return m_level; }
    QString partial() const { return m_partial; }
    QString error() const { return m_error; }
    QString errorUrl() const { return m_errorUrl; }
    QString instantLabel() const { return m_instantLabel; }
    int instantSerial() const { return m_instantSerial; }
    bool hud() const { return m_hud || (m_listening && gameMode()); }
    bool instantActive() const;
    bool gameMode() const;
    QString pttKey() const;
    QString pttLabel() const;
    QVariantList devices() const { return m_devices; }
    QVariantMap micTest() const { return m_micTest; }
    bool testingMic() const { return m_testingMic; }
    QString askDownload() const { return m_askDownload; }
    QString engine() const;
    bool calling() const { return m_calling; }
    bool wakeEnabled() const;
    bool wakeArmed() const { return m_listening && m_wakeSession && !m_awake; }
    void setSpeech(SpeechController *speech) { m_speech = speech; }

    // Click the mic: start or stop listening. Without the model, asks to download it first.
    Q_INVOKABLE void toggle();
    Q_INVOKABLE void start();
    Q_INVOKABLE void stop(bool flush = true);
    Q_INVOKABLE void refresh();
    // Ask before downloading (the sheet), then download after the yes; `instead` downloads
    // another model than the one asked about (the sheet's smaller choice).
    Q_INVOKABLE void requestDownload(const QString &model);
    Q_INVOKABLE void confirmDownload(bool yes, const QString &instead = QString());
    Q_INVOKABLE void cancelInstall();
    Q_INVOKABLE void remove(const QString &what);
    Q_INVOKABLE void listDevices();
    Q_INVOKABLE void testMic();
    Q_INVOKABLE void warm();
    Q_INVOKABLE void dismissError();
    Q_INVOKABLE void openUrl(const QString &url);
    Q_INVOKABLE QString formatSize(double bytes) const;

signals:
    void statusChanged();
    void downloadChanged();
    void stateChanged();
    void levelChanged();
    void partialChanged();
    void errorChanged();
    void instantChanged();
    void settingsChanged();
    void devicesChanged();
    void micTestChanged();
    void askDownloadChanged();
    // A finished phrase for the message box, and "send it" (auto-send or the voice command).
    void appendToComposer(const QString &text);
    void submitComposer();
    // You started talking (mic, push to talk): Serika stops speaking.
    void talkStarted();
    // A request said after "Hey Serika" (computer: it goes to Pilot).
    void wakeRequest(bool computer);

protected:
    bool eventFilter(QObject *watched, QEvent *event) override;

private:
    void onEvent(const QVariantMap &event);
    void onReply(const QString &method, bool ok, const QString &error, const QVariant &result);
    void onFinal(const QVariantMap &event);
    void setError(const QString &text, const QString &url = QString());
    QVariant ui(const char *key, const QVariant &fallback) const;
    QVariantMap options() const;
    void reconfigure();
    void flushNotes();
    void loadDemo(const QString &scene);
    bool matchesPtt(int key, Qt::KeyboardModifiers mods) const;
    void startAfterPermission();
    void startCall();
    // Wake-word mode: start (or end) the background session that waits for "Hey Serika".
    void syncWake();
    void startWake();
    void route(const QString &text, bool handsFree);

    IpcClient *m_ipc;
    PilotController *m_pilot;
    QVariantMap m_status;
    QString m_installing;
    double m_done = 0;
    double m_total = 0;
    QString m_downloadError;
    bool m_listening = false;
    bool m_loading = false;
    bool m_starting = false;
    bool m_speaking = false;
    double m_level = 0;
    QString m_partial;
    QString m_error;
    QString m_errorUrl;
    QString m_instantLabel;
    int m_instantSerial = 0;
    bool m_hud = false;
    QVariantList m_devices;
    QVariantMap m_micTest;
    bool m_testingMic = false;
    QString m_askDownload;
    QStringList m_pendingNotes;
    QString m_demo;
    // Push to talk: held means listening only while the key is down; a quick tap toggles.
    bool m_pttDown = false;
    bool m_pttWasListening = false;
    QElapsedTimer m_pttTimer;
    QTimer m_hudTimer;
    QTimer m_partialTimer;
    QVariantMap m_lastOptions;
    QString m_warmed;
    SpeechController *m_speech = nullptr;
    bool m_calling = false;
    bool m_pendingCall = false;
    // The session running is the wake-word one, and it heard "Hey Serika" (or a follow-up may
    // come without it).
    bool m_wakeSession = false;
    bool m_awake = false;
    // Go back to waiting for "Hey Serika" once the session you started has stopped.
    bool m_rearm = false;
    // A request that needs Pilot, said while the Pilot usage note is up.
    QString m_wakePending;
    QTimer m_wakePendingTimer;
};
