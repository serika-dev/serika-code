#pragma once

#include <QObject>
#include <QStringList>
#include <QTimer>
#include <QVariantList>
#include <QVariantMap>

class IpcClient;

// Spoken replies: Serika reads her answers aloud as they stream in, a sentence at a time, with
// Fish Audio (when a key is saved) or the system voice. Exposed to QML as `speech`. The backend
// (crates/serika-runtime/src/speech.rs) cleans the Markdown, speaks, and stops at once when
// someone talks over her. The Fish Audio key goes to the backend once and is kept in the
// system credential store; this side only learns whether one is set.
class SpeechController : public QObject {
    Q_OBJECT
    Q_PROPERTY(bool keySet READ keySet NOTIFY statusChanged)
    Q_PROPERTY(bool localSupported READ localSupported NOTIFY statusChanged)
    Q_PROPERTY(QVariantList fishVoices READ fishVoices NOTIFY statusChanged)
    Q_PROPERTY(QVariantList fishModels READ fishModels NOTIFY statusChanged)
    Q_PROPERTY(QStringList callLanguages READ callLanguages NOTIFY statusChanged)
    Q_PROPERTY(QStringList localVoices READ localVoices NOTIFY localVoicesChanged)
    // Your serika.dev voices and the public ones: [{id (Fish voice ID), name, own, public, character}].
    Q_PROPERTY(QVariantList serikaVoices READ serikaVoices NOTIFY serikaVoicesChanged)
    // The Fish voice in use: picked here, else the one picked on serika.dev, else Clara.
    Q_PROPERTY(QString fishVoice READ fishVoice NOTIFY settingsChanged)
    // Speak replies (Settings › Voice).
    Q_PROPERTY(bool enabled READ enabled NOTIFY settingsChanged)
    // The voice that speaks: "fish" (your key), "serika" (Fish Audio included with Serika+) or
    // "local". Automatic: your key, else Serika+, else this computer's voice.
    Q_PROPERTY(QString engine READ engine NOTIFY settingsChanged)
    Q_PROPERTY(bool speaking READ speaking NOTIFY speakingChanged)
    Q_PROPERTY(QString error READ error NOTIFY errorChanged)
    Q_PROPERTY(bool savingKey READ savingKey NOTIFY statusChanged)
    // Fish Audio comes with the Serika+ plan (signed in, premium): no key needed.
    Q_PROPERTY(bool included READ included NOTIFY settingsChanged)
    // Serika's referral link for getting a Fish Audio API key.
    Q_PROPERTY(QString signupUrl READ signupUrl CONSTANT)

public:
    explicit SpeechController(IpcClient *ipc, QObject *parent = nullptr);

    bool keySet() const { return m_status.value(QStringLiteral("keySet")).toBool(); }
    bool localSupported() const { return m_status.value(QStringLiteral("localSupported"), true).toBool(); }
    QVariantList fishVoices() const { return m_status.value(QStringLiteral("fishVoices")).toList(); }
    QVariantList fishModels() const { return m_status.value(QStringLiteral("fishModels")).toList(); }
    QStringList callLanguages() const { return m_status.value(QStringLiteral("callLanguages")).toStringList(); }
    QStringList localVoices() const { return m_localVoices; }
    QVariantList serikaVoices() const { return m_serikaVoices; }
    bool enabled() const;
    QString engine() const;
    bool speaking() const { return m_speaking; }
    QString error() const { return m_error; }
    bool savingKey() const { return m_savingKey; }
    bool included() const;
    QString signupUrl() const { return QStringLiteral("https://fish.audio/?fpr=serika"); }
    // Fish Audio is usable at all: your own key, or Serika+.
    bool cloudReady() const { return keySet() || included(); }
    // The Fish voice chosen in Settings (a Voice Library reference ID).
    QString fishVoice() const;

    Q_INVOKABLE void refresh();
    Q_INVOKABLE void setKey(const QString &key);
    Q_INVOKABLE void clearKey();
    Q_INVOKABLE void stop();
    Q_INVOKABLE void preview();
    Q_INVOKABLE void listLocalVoices();
    Q_INVOKABLE void listSerikaVoices();
    Q_INVOKABLE void dismissError();

    // During a Fish Audio call every reply is spoken there, whatever the toggle says.
    void setCalling(bool on) { m_calling = on; }

signals:
    void statusChanged();
    void localVoicesChanged();
    void serikaVoicesChanged();
    void settingsChanged();
    void speakingChanged();
    void errorChanged();

private:
    void onEvent(const QVariantMap &event);
    void onStreamed();
    void onFinished(bool completed);
    void send(bool last);
    bool shouldSpeak() const;
    QVariant ui(const char *key, const QVariant &fallback) const;
    void setError(const QString &text);
    void setSpeaking(bool on);

    IpcClient *m_ipc;
    QVariantMap m_status;
    QStringList m_localVoices;
    QVariantList m_serikaVoices;
    // The voice picked on serika.dev (its Fish ID), the default when none is picked here.
    QString m_serikaSelected;
    bool m_speaking = false;
    bool m_calling = false;
    bool m_savingKey = false;
    QString m_error;
    QTimer m_pace;
    // The reply being spoken (IpcClient::assistantSerial), and whether it was cut off.
    int m_serial = -1;
    bool m_skip = false;
    int m_previews = 0;
};
