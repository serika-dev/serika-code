#include "persona.h"
#include "ipcclient.h"

#include <QJsonDocument>
#include <QJsonObject>

namespace {
QString str(const QVariantMap &map, const char *key) { return map.value(QLatin1String(key)).toString(); }

// --demo (screenshots): made-up characters, no network.
QVariantMap demoCharacter(const QString &id, const QString &name, const QString &description, bool own, bool favorite) {
    return {{QStringLiteral("id"), id},
            {QStringLiteral("name"), name},
            {QStringLiteral("avatar"), QString()},
            {QStringLiteral("description"), description},
            {QStringLiteral("own"), own},
            {QStringLiteral("favorite"), favorite}};
}
} // namespace

PersonaController::PersonaController(IpcClient *ipc, QObject *parent) : QObject(parent), m_ipc(ipc) {
    connect(ipc, &IpcClient::voiceEvent, this, &PersonaController::onEvent);
    connect(ipc, &IpcClient::personaChanged, this, &PersonaController::currentChanged);
    // A new chat starts with the character you picked last; an open chat keeps its own.
    connect(ipc, &IpcClient::activeSessionChanged, this, &PersonaController::restoreDefault);
    connect(ipc, &IpcClient::uiChanged, this, &PersonaController::restoreDefault);
    restoreDefault();
    // Screenshots of a chat with a character: SERIKA_PERSONA_DEMO=1 with --demo.
    if (ipc->isDemo() && !qEnvironmentVariable("SERIKA_PERSONA_DEMO").isEmpty()) {
        demoResults(QString());
        choose(QStringLiteral("d1"));
    }
}

QVariantMap PersonaController::current() const { return m_ipc->persona(); }

QString PersonaController::voice() const { return str(m_ipc->persona(), "voice"); }

void PersonaController::restoreDefault() {
    // Kept as JSON text: preferences hold only text, numbers and switches.
    if (m_ipc->activeSession().isEmpty())
        m_ipc->setPersona(QJsonDocument::fromJson(m_ipc->ui().value(QStringLiteral("persona")).toString().toUtf8()).object().toVariantMap());
}

void PersonaController::apply(const QVariantMap &persona) {
    m_ipc->setUi(QStringLiteral("persona"), persona.isEmpty() ? QString()
                                                               : QString::fromUtf8(QJsonDocument(QJsonObject::fromVariantMap(persona)).toJson(QJsonDocument::Compact)));
    m_ipc->setPersona(persona);
}

void PersonaController::search(const QString &query) {
    m_query = query;
    m_error.clear();
    if (m_ipc->isDemo()) {
        demoResults(query);
        return;
    }
    if (!m_ipc->signedIn()) {
        m_results.clear();
        m_loading = false;
        m_error = tr("Sign in to serika.dev to pick a character.");
        emit resultsChanged();
        return;
    }
    m_loading = true;
    emit resultsChanged();
    m_ipc->voiceCall(QStringLiteral("persona.list"), {{QStringLiteral("query"), query}});
}

void PersonaController::choose(const QString &id) {
    if (id.isEmpty()) {
        clear();
        return;
    }
    if (m_ipc->isDemo()) {
        for (const QVariant &item : std::as_const(m_results)) {
            QVariantMap c = item.toMap();
            if (str(c, "id") == id) {
                c.insert(QStringLiteral("personality"), QStringLiteral("Cheerful and a little smug."));
                apply(c);
            }
        }
        return;
    }
    m_choosing = id;
    m_error.clear();
    emit resultsChanged();
    m_ipc->voiceCall(QStringLiteral("persona.get"), {{QStringLiteral("id"), id}});
}

void PersonaController::clear() {
    m_choosing.clear();
    emit resultsChanged();
    apply({});
}

void PersonaController::onEvent(const QVariantMap &event) {
    if (str(event, "kind") != QLatin1String("reply"))
        return;
    const QString method = str(event, "method");
    const bool ok = event.value(QStringLiteral("ok")).toBool();
    if (method == QLatin1String("persona.list")) {
        m_loading = false;
        if (ok)
            m_results = event.value(QStringLiteral("result")).toMap().value(QStringLiteral("characters")).toList();
        else
            m_error = str(event, "error");
        emit resultsChanged();
    } else if (method == QLatin1String("persona.get")) {
        const QVariantMap persona = event.value(QStringLiteral("result")).toMap();
        // Only the latest click counts.
        if (ok && str(persona, "id") == m_choosing)
            apply(persona);
        else if (!ok)
            m_error = str(event, "error");
        m_choosing.clear();
        emit resultsChanged();
    }
}

void PersonaController::demoResults(const QString &query) {
    const QVariantList all{
        demoCharacter(QStringLiteral("d1"), QStringLiteral("Mika Hoshino"), QStringLiteral("A cheerful engineer who explains everything twice."), true, false),
        demoCharacter(QStringLiteral("d2"), QStringLiteral("Professor Quill"), QStringLiteral("A patient old teacher with a fondness for footnotes."), true, false),
        demoCharacter(QStringLiteral("d3"), QStringLiteral("Captain Nova"), QStringLiteral("Starship captain. Gives orders, ships on time."), false, true),
        demoCharacter(QStringLiteral("d4"), QStringLiteral("Byte"), QStringLiteral("A tiny robot that loves clean diffs."), false, false),
        demoCharacter(QStringLiteral("d5"), QStringLiteral("Lady Verity"), QStringLiteral("A detective who never guesses."), false, false),
    };
    m_results.clear();
    for (const QVariant &item : all)
        if (query.trimmed().isEmpty() || str(item.toMap(), "name").contains(query.trimmed(), Qt::CaseInsensitive))
            m_results.append(item);
    m_loading = false;
    emit resultsChanged();
}
