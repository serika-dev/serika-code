#include "speech.h"
#include "ipcclient.h"

namespace {
QString str(const QVariantMap &map, const char *key) { return map.value(QLatin1String(key)).toString(); }
// Clara, the first of Fish Audio's Live 3 voices.
const char *const kDefaultFishVoice = "1c8ce946e6c847e6a3b32a88cce2a1e4";
} // namespace

SpeechController::SpeechController(IpcClient *ipc, QObject *parent) : QObject(parent), m_ipc(ipc) {
    connect(ipc, &IpcClient::voiceEvent, this, &SpeechController::onEvent);
    connect(ipc, &IpcClient::uiChanged, this, &SpeechController::settingsChanged);
    connect(ipc, &IpcClient::accountChanged, this, &SpeechController::settingsChanged);
    connect(ipc, &IpcClient::assistantStreamed, this, &SpeechController::onStreamed);
    connect(ipc, &IpcClient::assistantFinished, this, &SpeechController::onFinished);
    connect(ipc, &IpcClient::stopRequested, this, &SpeechController::stop);
    // Sentences go out at most five times a second; the backend speaks only whole ones.
    m_pace.setSingleShot(true);
    m_pace.setInterval(200);
    connect(&m_pace, &QTimer::timeout, this, [this]() { send(false); });
    if (qEnvironmentVariable("SERIKA_VOICE_DEMO").isEmpty())
    {
        QTimer::singleShot(1500, this, &SpeechController::refresh);
        QTimer::singleShot(2500, this, &SpeechController::listSerikaVoices);
    }
    else
        m_status = {{QStringLiteral("keySet"), false},
                    {QStringLiteral("localSupported"), true},
                    {QStringLiteral("fishVoices"), QVariantList{QVariantMap{{QStringLiteral("name"), QStringLiteral("Clara")}, {QStringLiteral("id"), QString::fromLatin1(kDefaultFishVoice)}}}},
                    {QStringLiteral("fishModels"), QVariantList{QVariantMap{{QStringLiteral("id"), QStringLiteral("s3-pro")}, {QStringLiteral("label"), QStringLiteral("S3 Pro")}}}},
                    {QStringLiteral("callLanguages"), QStringList{QStringLiteral("en")}}};
}

QVariant SpeechController::ui(const char *key, const QVariant &fallback) const {
    const QVariant value = m_ipc->ui().value(QLatin1String(key));
    return value.isValid() && !value.isNull() ? value : fallback;
}

bool SpeechController::enabled() const { return ui("speakReplies", false).toBool(); }

bool SpeechController::included() const { return m_ipc->signedIn() && m_ipc->isPremium(); }

QString SpeechController::engine() const {
    const QString chosen = ui("speechEngine", QStringLiteral("auto")).toString();
    if (chosen == QLatin1String("fish") || chosen == QLatin1String("local") || chosen == QLatin1String("serika"))
        return chosen;
    if (keySet())
        return QStringLiteral("fish");
    return included() ? QStringLiteral("serika") : QStringLiteral("local");
}

QString SpeechController::fishVoice() const {
    const QString chosen = ui("speechFishVoice", QString()).toString().trimmed();
    if (!chosen.isEmpty())
        return chosen;
    // The voice picked on serika.dev, then Clara.
    return m_serikaSelected.isEmpty() ? QString::fromLatin1(kDefaultFishVoice) : m_serikaSelected;
}

bool SpeechController::shouldSpeak() const {
    if (m_calling)
        return true;
    if (!enabled())
        return false;
    const QString e = engine();
    if (e == QLatin1String("fish"))
        return keySet();
    if (e == QLatin1String("serika"))
        return included();
    return localSupported();
}

void SpeechController::refresh() { m_ipc->voiceCall(QStringLiteral("speech.status")); }

void SpeechController::setKey(const QString &key) {
    if (key.trimmed().isEmpty())
        return;
    m_savingKey = true;
    setError(QString());
    emit statusChanged();
    m_ipc->voiceCall(QStringLiteral("speech.setKey"), {{QStringLiteral("key"), key.trimmed()}});
}

void SpeechController::clearKey() {
    m_savingKey = true;
    emit statusChanged();
    m_ipc->voiceCall(QStringLiteral("speech.setKey"), {{QStringLiteral("key"), QString()}});
}

void SpeechController::stop() {
    m_pace.stop();
    m_skip = true; // the rest of this reply stays quiet
    if (m_speaking || m_calling)
        m_ipc->voiceCall(QStringLiteral("speech.stop"));
    setSpeaking(false);
}

void SpeechController::preview() {
    setError(QString());
    m_ipc->voiceCall(QStringLiteral("speech.say"),
                     {{QStringLiteral("id"), QStringLiteral("preview-%1").arg(++m_previews)},
                      {QStringLiteral("text"), tr("Hi, I'm Serika. This is how my answers will sound.")},
                      {QStringLiteral("last"), true},
                      {QStringLiteral("engine"), engine()},
                      {QStringLiteral("voice"), engine() != QLatin1String("local") ? fishVoice() : ui("speechLocalVoice", QString()).toString()},
                      {QStringLiteral("model"), ui("speechFishModel", QStringLiteral("s3-pro")).toString()},
                      {QStringLiteral("rate"), ui("speechRate", 0).toInt()}});
}

void SpeechController::listLocalVoices() { m_ipc->voiceCall(QStringLiteral("speech.localVoices")); }

void SpeechController::listSerikaVoices() {
    if (m_ipc->signedIn())
        m_ipc->voiceCall(QStringLiteral("speech.serikaVoices"));
}

void SpeechController::dismissError() { setError(QString()); }

void SpeechController::onStreamed() {
    if (m_ipc->assistantSerial() != m_serial) {
        m_serial = m_ipc->assistantSerial();
        m_skip = false;
    }
    if (m_skip || !shouldSpeak())
        return;
    if (!m_pace.isActive())
        m_pace.start();
}

void SpeechController::onFinished(bool completed) {
    m_pace.stop();
    if (m_ipc->assistantSerial() != m_serial || m_skip || !shouldSpeak())
        return;
    if (completed)
        send(true);
    else
        stop();
}

void SpeechController::send(bool last) {
    const QString text = m_ipc->lastAssistantText();
    if (text.trimmed().isEmpty() && !last)
        return;
    // During a call the backend sends the text to the call, whatever the engine.
    const QString e = engine();
    const bool cloud = m_calling || e != QLatin1String("local");
    // A serika.dev character the agent plays speaks with its own voice, when it has one.
    const QVariantMap persona = m_ipc->persona();
    const QString personaVoice = cloud && !m_calling ? str(persona, "voice") : QString();
    m_ipc->voiceCall(QStringLiteral("speech.say"),
                     {{QStringLiteral("id"), QStringLiteral("reply-%1").arg(m_serial)},
                      {QStringLiteral("text"), text},
                      {QStringLiteral("last"), last},
                      {QStringLiteral("engine"), e},
                      {QStringLiteral("voice"), !personaVoice.isEmpty() ? personaVoice : cloud ? fishVoice() : ui("speechLocalVoice", QString()).toString()},
                      {QStringLiteral("character"), personaVoice.isEmpty() ? QString() : str(persona, "id")},
                      {QStringLiteral("model"), ui("speechFishModel", QStringLiteral("s3-pro")).toString()},
                      {QStringLiteral("rate"), ui("speechRate", 0).toInt()}});
}

void SpeechController::setError(const QString &text) {
    if (m_error == text)
        return;
    m_error = text;
    emit errorChanged();
}

void SpeechController::setSpeaking(bool on) {
    if (m_speaking == on)
        return;
    m_speaking = on;
    emit speakingChanged();
}

void SpeechController::onEvent(const QVariantMap &event) {
    const QString kind = str(event, "kind");
    if (kind == QLatin1String("speak")) {
        setSpeaking(event.value(QStringLiteral("on")).toBool());
    } else if (kind == QLatin1String("barge")) {
        setSpeaking(false);
    } else if (kind == QLatin1String("warning") && str(event, "code") == QLatin1String("speak")) {
        setError(str(event, "message"));
    } else if (kind == QLatin1String("reply")) {
        const QString method = str(event, "method");
        const bool ok = event.value(QStringLiteral("ok")).toBool();
        if (method == QLatin1String("speech.status") || method == QLatin1String("speech.setKey")) {
            if (method == QLatin1String("speech.setKey")) {
                m_savingKey = false;
                if (!ok)
                    setError(str(event, "error"));
            }
            if (ok)
                m_status = event.value(QStringLiteral("result")).toMap();
            emit statusChanged();
            emit settingsChanged(); // Automatic follows whether a key is set
        } else if (method == QLatin1String("speech.localVoices")) {
            if (ok) {
                m_localVoices = event.value(QStringLiteral("result")).toStringList();
                emit localVoicesChanged();
            }
        } else if (method == QLatin1String("speech.serikaVoices")) {
            if (ok) {
                const QVariantMap result = event.value(QStringLiteral("result")).toMap();
                m_serikaVoices = result.value(QStringLiteral("voices")).toList();
                m_serikaSelected = result.value(QStringLiteral("selected")).toString();
                emit serikaVoicesChanged();
                emit settingsChanged();
            }
        } else if (method == QLatin1String("speech.say") && !ok) {
            setError(str(event, "error"));
        }
    }
}
