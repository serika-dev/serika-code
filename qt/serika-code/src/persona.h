#pragma once

#include <QObject>
#include <QVariantList>
#include <QVariantMap>

class IpcClient;

// Characters from serika.dev the agent can play in a chat (its persona). Exposed to QML as
// `personas`. The picker lists yours, your favourites and public ones (persona.list); picking
// one fetches it in full (persona.get) and makes it this chat's and the default for new chats.
// The runtime (crates/serika-runtime/src/persona.rs) keeps it with the chat and tells the model
// to speak as that character, never changing what it may do.
class PersonaController : public QObject {
    Q_OBJECT
    // The chat's character ({} for none, which is Serika herself): {id, name, avatar, voice, …}.
    Q_PROPERTY(QVariantMap current READ current NOTIFY currentChanged)
    // The picker's list: [{id, name, avatar, description, own, favorite}].
    Q_PROPERTY(QVariantList results READ results NOTIFY resultsChanged)
    Q_PROPERTY(bool loading READ loading NOTIFY resultsChanged)
    // The character being fetched after a click, until it arrives.
    Q_PROPERTY(QString choosing READ choosing NOTIFY resultsChanged)
    Q_PROPERTY(QString error READ error NOTIFY resultsChanged)

public:
    explicit PersonaController(IpcClient *ipc, QObject *parent = nullptr);

    QVariantMap current() const;
    QVariantList results() const { return m_results; }
    bool loading() const { return m_loading; }
    QString choosing() const { return m_choosing; }
    QString error() const { return m_error; }
    // The character's serika.dev voice (a Fish voice ID), empty when there is none.
    QString voice() const;

    Q_INVOKABLE void search(const QString &query);
    Q_INVOKABLE void choose(const QString &id);
    // Back to Serika (no character).
    Q_INVOKABLE void clear();

signals:
    void currentChanged();
    void resultsChanged();

private:
    void onEvent(const QVariantMap &event);
    void apply(const QVariantMap &persona);
    void restoreDefault();
    void demoResults(const QString &query);

    IpcClient *m_ipc;
    QVariantList m_results;
    bool m_loading = false;
    QString m_choosing, m_error, m_query;
};
