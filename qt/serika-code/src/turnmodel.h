#pragma once

#include <QAbstractListModel>
#include <QList>
#include <QString>
#include <QTimer>
#include <QVariantList>

struct Turn {
    QString role;
    QString raw;       // exactly what the model produced, used while streaming
    QString content;   // raw text with tool-call fences removed
    QString reasoning;
    QVariantList tools;
    QVariantList attachments; // files and images sent with a user message
    QString model;            // model that wrote an assistant reply
    QString switchFrom;       // role "switch": the chat moved from this model…
    QString switchTo;         // …to this one
    bool streaming = false;
    int shown = -1;           // while a reply is typed out: how much of content is on screen (-1: all)
    int roundStart = 0;       // where this round's text begins in raw, for a round that is asked again
    int reasoningStart = 0;   // the same, in reasoning
    QString pendingText;      // streamed text not on screen yet; it goes up once per frame
    QString pendingReasoning;
};

/// Chat turns for the thread view. Row-level updates keep the list from resetting
/// (and jumping) while tokens stream in.
class TurnModel : public QAbstractListModel {
    Q_OBJECT
    Q_PROPERTY(int count READ count NOTIFY countChanged)

public:
    enum Role { TurnRole = Qt::UserRole + 1, ContentRole, ReasoningRole, ToolsRole, StreamingRole, AttachmentsRole, ModelRole, SwitchFromRole, SwitchToRole };

    explicit TurnModel(QObject *parent = nullptr);

    int count() const { return int(m_turns.size()); }
    int rowCount(const QModelIndex &parent = QModelIndex()) const override;
    QVariant data(const QModelIndex &index, int role) const override;
    QHash<int, QByteArray> roleNames() const override;

    void replaceAll(const QVariantList &turns);
    void clear();
    int append(const Turn &turn);
    void insert(int row, const Turn &turn);
    Turn *last();
    // The reply being written, with every streamed piece applied.
    Turn *lastAssistant(int *row = nullptr);
    // A streamed piece for the reply being written. Pieces are gathered and applied together
    // once per frame: a fast model sends hundreds a second, and each one used to re-parse
    // the whole reply and redraw it.
    void stream(bool reasoning, const QString &text);
    // Apply streamed pieces now.
    void flush();
    void changed(int row, const QList<int> &roles);
    // Streamed text arrived for a row. Short pieces show at once. A whole reply
    // that lands in one piece catches up. shownBefore is how much was on screen.
    void reveal(int row, int shownBefore);
    // The turn ended: show whatever is still waiting to be typed.
    void showAll();
    const QList<Turn> &turns() const { return m_turns; }

    static QString stripToolFences(const QString &raw);

signals:
    void countChanged();

private:
    void pace();
    Turn *findLastAssistant(int *row);

    QList<Turn> m_turns;
    QTimer m_pace;
    QTimer m_flush;
    int m_pendingRow = -1;
};
