#include "turnmodel.h"

#include <QRegularExpression>
#include <QVariantMap>

TurnModel::TurnModel(QObject *parent) : QAbstractListModel(parent) {
    m_pace.setInterval(16);
    m_pace.setTimerType(Qt::PreciseTimer);
    connect(&m_pace, &QTimer::timeout, this, &TurnModel::pace);
    // About two frames: smooth to the eye, and the markdown is parsed at most ~40 times a second.
    m_flush.setInterval(24);
    m_flush.setSingleShot(true);
    m_flush.setTimerType(Qt::PreciseTimer);
    connect(&m_flush, &QTimer::timeout, this, &TurnModel::flush);
}

int TurnModel::rowCount(const QModelIndex &parent) const {
    return parent.isValid() ? 0 : int(m_turns.size());
}

QVariant TurnModel::data(const QModelIndex &index, int role) const {
    if (!index.isValid() || index.row() < 0 || index.row() >= m_turns.size())
        return {};
    const Turn &turn = m_turns.at(index.row());
    switch (role) {
    case TurnRole:
        return turn.role;
    case ContentRole:
        return turn.shown >= 0 ? turn.content.left(turn.shown) : turn.content;
    case ReasoningRole:
        return turn.reasoning;
    case ToolsRole:
        return turn.tools;
    case StreamingRole:
        // Still typing out counts as streaming, so the footer waits for the last word.
        return turn.streaming || turn.shown >= 0;
    case AttachmentsRole:
        return turn.attachments;
    case ModelRole:
        return turn.model;
    case SwitchFromRole:
        return turn.switchFrom;
    case SwitchToRole:
        return turn.switchTo;
    default:
        return {};
    }
}

QHash<int, QByteArray> TurnModel::roleNames() const {
    return {
        {TurnRole, "turn"},
        {ContentRole, "content"},
        {ReasoningRole, "reasoning"},
        {ToolsRole, "tools"},
        {StreamingRole, "streaming"},
        {AttachmentsRole, "attachments"},
        {ModelRole, "replyModel"},
        {SwitchFromRole, "switchFrom"},
        {SwitchToRole, "switchTo"},
    };
}

void TurnModel::replaceAll(const QVariantList &turns) {
    m_pace.stop();
    m_flush.stop();
    m_pendingRow = -1;
    beginResetModel();
    m_turns.clear();
    for (const QVariant &item : turns) {
        const QVariantMap map = item.toMap();
        Turn turn;
        turn.role = map.value(QStringLiteral("role")).toString();
        turn.raw = map.value(QStringLiteral("content")).toString();
        turn.content = turn.raw;
        turn.reasoning = map.value(QStringLiteral("reasoning")).toString();
        turn.tools = map.value(QStringLiteral("tools")).toList();
        turn.attachments = map.value(QStringLiteral("attachments")).toList();
        turn.model = map.value(QStringLiteral("model")).toString();
        turn.switchFrom = map.value(QStringLiteral("from")).toString();
        turn.switchTo = map.value(QStringLiteral("to")).toString();
        m_turns.append(turn);
    }
    endResetModel();
    emit countChanged();
}

void TurnModel::clear() {
    m_pace.stop();
    m_flush.stop();
    m_pendingRow = -1;
    if (m_turns.isEmpty())
        return;
    beginResetModel();
    m_turns.clear();
    endResetModel();
    emit countChanged();
}

int TurnModel::append(const Turn &turn) {
    flush();
    const int row = int(m_turns.size());
    beginInsertRows(QModelIndex(), row, row);
    m_turns.append(turn);
    endInsertRows();
    emit countChanged();
    return row;
}

void TurnModel::insert(int row, const Turn &turn) {
    flush();   // rows move below; pending text must land on the row it was meant for
    row = qBound(0, row, int(m_turns.size()));
    beginInsertRows(QModelIndex(), row, row);
    m_turns.insert(row, turn);
    endInsertRows();
    emit countChanged();
}

Turn *TurnModel::last() { return m_turns.isEmpty() ? nullptr : &m_turns.last(); }

Turn *TurnModel::lastAssistant(int *row) {
    flush();
    return findLastAssistant(row);
}

Turn *TurnModel::findLastAssistant(int *row) {
    for (int i = int(m_turns.size()) - 1; i >= 0; --i) {
        if (m_turns.at(i).role == QLatin1String("assistant")) {
            if (row)
                *row = i;
            return &m_turns[i];
        }
    }
    return nullptr;
}

void TurnModel::stream(bool reasoning, const QString &text) {
    if (text.isEmpty())
        return;
    int row = -1;
    Turn *turn = findLastAssistant(&row);
    if (!turn)
        return;
    if (m_pendingRow >= 0 && m_pendingRow != row)
        flush();
    m_pendingRow = row;
    (reasoning ? turn->pendingReasoning : turn->pendingText) += text;
    if (!m_flush.isActive())
        m_flush.start();
}

void TurnModel::flush() {
    m_flush.stop();
    const int row = m_pendingRow;
    m_pendingRow = -1;
    if (row < 0 || row >= m_turns.size())
        return;
    Turn &turn = m_turns[row];
    if (!turn.pendingReasoning.isEmpty()) {
        turn.reasoning += turn.pendingReasoning;
        turn.pendingReasoning.clear();
        changed(row, {ReasoningRole});
    }
    if (turn.pendingText.isEmpty())
        return;
    const int before = int(turn.content.size());
    turn.raw += turn.pendingText;
    turn.pendingText.clear();
    turn.content = stripToolFences(turn.raw);
    if (turn.content.size() < before) {
        // A closed tool fence made the text shorter: show that at once.
        turn.shown = -1;
        changed(row, {ContentRole, StreamingRole});
    } else if (turn.content.size() > before) {
        reveal(row, before);
    }
}

void TurnModel::changed(int row, const QList<int> &roles) {
    const QModelIndex idx = index(row);
    emit dataChanged(idx, idx, roles);
}

void TurnModel::reveal(int row, int shownBefore) {
    if (row < 0 || row >= m_turns.size())
        return;
    Turn &turn = m_turns[row];
    if (turn.shown < 0)
        turn.shown = qBound(0, shownBefore, int(turn.content.size()));
    // A live token is a short piece. Show it now. The typing pace is only for a
    // whole reply that arrives in one block.
    if (int(turn.content.size()) - turn.shown <= 480) {
        turn.shown = -1;
        changed(row, {ContentRole, StreamingRole});
        return;
    }
    if (!m_pace.isActive())
        m_pace.start();
}

void TurnModel::showAll() {
    flush();
    m_pace.stop();
    for (int row = 0; row < m_turns.size(); ++row) {
        if (m_turns[row].shown < 0)
            continue;
        m_turns[row].shown = -1;
        changed(row, {ContentRole, StreamingRole});
    }
}

// One frame of typing, for a reply that arrived as one block. It catches up
// quickly, and showAll() finishes it when the turn ends.
void TurnModel::pace() {
    bool busy = false;
    for (int row = 0; row < m_turns.size(); ++row) {
        Turn &turn = m_turns[row];
        if (turn.shown < 0)
            continue;
        const int total = int(turn.content.size());
        const int backlog = total - turn.shown;
        if (backlog <= 480) {
            turn.shown = -1;
            changed(row, {ContentRole, StreamingRole});
            continue;
        }
        int next = turn.shown + qBound(80, backlog / 6, 800);
        // Finish the word in progress, if it ends soon.
        for (int i = next, end = qMin(total, next + 12); i < end; ++i) {
            if (turn.content.at(i).isSpace()) {
                next = i;
                break;
            }
        }
        next = qMin(next, total);
        if (next < total && turn.content.at(next).isLowSurrogate())
            ++next;
        turn.shown = next >= total ? -1 : next;
        if (turn.shown < 0)
            changed(row, {ContentRole, StreamingRole});
        else
            changed(row, {ContentRole});
        busy = busy || turn.shown >= 0;
    }
    if (!busy)
        m_pace.stop();
}

QString TurnModel::stripToolFences(const QString &raw) {
    static const QRegularExpression closed(
        QStringLiteral("```(?:serika[-_]tool|tool_call|tool)[ \\t]*\\n.*?```\\n?"),
        QRegularExpression::DotMatchesEverythingOption);
    static const QRegularExpression open(
        QStringLiteral("```(?:serika[-_]tool|tool_call|tool)[ \\t]*(?:\\n.*)?$"),
        QRegularExpression::DotMatchesEverythingOption);
    static const QRegularExpression solarClosed(
        QStringLiteral("<\\|tool_call:start\\|>.*?<\\|tool_call:end\\|>\\n?"),
        QRegularExpression::DotMatchesEverythingOption);
    static const QRegularExpression solarOpen(
        QStringLiteral("<\\|tool_call:start\\|>.*$"),
        QRegularExpression::DotMatchesEverythingOption);
    static const QRegularExpression xmlClosed(
        QStringLiteral("<tool_call>.*?</tool_call>\\n?"),
        QRegularExpression::DotMatchesEverythingOption);
    static const QRegularExpression xmlOpen(
        QStringLiteral("<tool_call>.*$"),
        QRegularExpression::DotMatchesEverythingOption);
    QString out = raw;
    out.remove(closed);
    out.remove(open);
    out.remove(solarClosed);
    out.remove(solarOpen);
    out.remove(xmlClosed);
    out.remove(xmlOpen);
    // The marker itself, still being typed: <|tool_call:star
    const int at = out.lastIndexOf(QStringLiteral("<|"));
    if (at >= 0) {
        const QString tail = out.mid(at);
        const QString start = QStringLiteral("<|tool_call:start|>");
        const QString end = QStringLiteral("<|tool_call:end|>");
        if (start.startsWith(tail) || end.startsWith(tail)
            || (tail.startsWith(start) && !tail.contains(end)))
            out.truncate(at);
    }
    const int xml = out.lastIndexOf(QStringLiteral("<tool_call"));
    if (xml >= 0) {
        const QString tail = out.mid(xml);
        const QString start = QStringLiteral("<tool_call>");
        if (start.startsWith(tail) || (tail.startsWith(start) && !tail.contains(QStringLiteral("</tool_call>"))))
            out.truncate(xml);
    }
    return out;
}
