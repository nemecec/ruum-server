import { formatWhenInline } from '../../components/format'
import { t, tr } from '../../i18n'
import { AgentName, Button, Grow, ListRow, Text } from '../../ui'
import type { Approval } from './api'
import { agentName, agentPerson, requestWhat, timeLeft, useNow } from './helpers'

/** "Claude Code for Jonas", with the agent mark (design-system 4.10). Agent names are untrusted text. */
export function RequestAgent({ a }: { a: Approval }) {
  const person = agentPerson(a)
  return (
    <AgentName srText={t('actor.agentSr')}>{person ? t('agent.for', { name: agentName(a), person }) : agentName(a)}</AgentName>
  )
}

/** "Claude Code for Jonas wants to delete every row of a table in garden." */
export function RequestSentence({ a, dbName }: { a: Approval; dbName: string }) {
  return <>{tr('database.request.wants', { who: <RequestAgent a={a} />, what: requestWhat(a, dbName) })}</>
}

/** A request card (design-system 4.24): who wants what, the row count, asked and ends, "Review". */
export function RequestCard({ a, dbName, onReview }: { a: Approval; dbName: string; onReview: (id: string) => void }) {
  const now = useNow()
  return (
    <ListRow>
      <Grow>
        <RequestSentence a={a} dbName={dbName} />
        <Text as="span" tone="muted" size="sm" block>
          {a.estimated_rows != null && `${t('database.request.rows', { n: a.estimated_rows })} `}
          {t('database.request.facts', { asked: formatWhenInline(a.created_at), left: timeLeft(a.expires_at, now) })}
        </Text>
      </Grow>
      <Button size="sm" aria-label={t('database.request.reviewNamed', { agent: agentName(a) })} onClick={() => onReview(a.id)}>
        {t('database.request.review')}
      </Button>
    </ListRow>
  )
}
