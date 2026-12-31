import { Link } from 'react-router'
import type { PagedState } from '../../api/usePagedApi'
import { usePagedApi } from '../../api/usePagedApi'
import { tenantPath } from '../../app/tenant'
import { formatDate, formatTime, formatWhenInline } from '../../components/format'
import { t } from '../../i18n'
import {
  AgentName,
  Badge,
  Button,
  Card,
  ConfirmButton,
  ErrorNote,
  Grow,
  List,
  ListEmpty,
  ListRow,
  Loaded,
  LoadMore,
  Stack,
  Text,
  Toolbar,
  useToast,
  type BadgeTone,
} from '../../ui'
import { listApprovals, listGrants, revokeGrant, type Agent, type Approval, type Database, type Grant } from './api'
import { agentBlock, canDecide, durationText, isActive, revealHidden, shownName, timeLeft, useNow, type AgentContext } from './helpers'
import { RequestCard } from './RequestCard'

const statusTone: Record<Approval['status'], BadgeTone> = {
  pending: 'warning',
  approved: 'success',
  denied: 'danger',
  expired: 'neutral',
  used: 'neutral',
}

/** The agent of a grant with its mark and its user: "Claude Code for Jonas". */
function GrantAgent({ g }: { g: Grant }) {
  const name = shownName(g.agent_display_name ?? t('actor.anAgent'))
  return (
    <AgentName srText={t('actor.agentSr')}>
      {g.granted_by_display_name ? t('agent.for', { name, person: g.granted_by_display_name }) : name}
    </AgentName>
  )
}

/**
 * The Agent access tab (S6, journeys J11): the intro and "Give access", the requests that wait,
 * the grants in force with "End now", the ended grants and the decided requests.
 */
export function AgentAccess(props: {
  db: Database
  tenantId: string
  meId: string
  ctx: AgentContext
  pending: PagedState<Approval>
  ownAgents: Agent[]
  agentsLoading: boolean
  onReview: (id: string) => void
  onGive: () => void
  onChanged: () => void
  version: number
}) {
  const { db, tenantId, meId, pending, version } = props
  const nodeId = db.node.id
  const now = useNow()
  const { toast } = useToast()
  const active = usePagedApi((cursor) => listGrants(tenantId, nodeId, cursor, true), [tenantId, nodeId, version])
  const all = usePagedApi((cursor) => listGrants(tenantId, nodeId, cursor), [tenantId, nodeId, version])
  const approvals = usePagedApi((cursor) => listApprovals(tenantId, nodeId, cursor), [tenantId, nodeId, version])
  // Give access needs the right to view the database (`my_permissions` is optional: without it,
  // nothing is offered) and an own agent that can get at least one kind of access here.
  const mayGive = db.my_permissions?.query_read === true && db.my_permissions.read_personal === true
  const canGive = mayGive && props.ownAgents.some((a) => !agentBlock(a, 'read_personal', props.ctx.ancestors, now))
  const name = db.node.name

  const pendingItems = pending.data?.items ?? []
  const mine = pendingItems.filter((a) => canDecide(a, db, meId, props.ctx).ok)
  const others = pendingItems.filter((a) => !canDecide(a, db, meId, props.ctx).ok)

  async function end(g: Grant) {
    await revokeGrant(tenantId, nodeId, g.id)
    toast(t('database.grant.ended', { kind: g.kind, agent: shownName(g.agent_display_name ?? t('actor.anAgent')) }))
    props.onChanged()
  }

  return (
    <Stack gap={5}>
      <Toolbar>
        <Text>{t('database.access.intro', { name })}</Text>
        {canGive && (
          <Button variant="primary" onClick={props.onGive}>
            {t('database.give')}
          </Button>
        )}
      </Toolbar>
      <ErrorNote error={props.ctx.agentsError ?? props.ctx.ancestorsError} />
      {mayGive && !canGive && !props.agentsLoading && props.ctx.ancestors && !props.ctx.agentsError && (
        <Text tone="muted">
          {t('database.noAgent', { name })} <Link to={tenantPath(tenantId, 'agents', 'connect')}>{t('database.connectAgent')}</Link>
        </Text>
      )}

      <Card aria-labelledby="access-waiting">
        <h2 id="access-waiting">{t('database.waiting')}</h2>
        <Loaded state={pending}>
          {() => (
            <List>
              {mine.length === 0 && <ListEmpty>{t('database.empty.waiting')}</ListEmpty>}
              {mine.map((a) => (
                <RequestCard key={a.id} a={a} dbName={name} onReview={props.onReview} />
              ))}
            </List>
          )}
        </Loaded>
        {others.length > 0 && (
          <>
            <h3>{t('database.waitingOthers')}</h3>
            <List>
              {others.map((a) => (
                <RequestCard key={a.id} a={a} dbName={name} onReview={props.onReview} />
              ))}
            </List>
          </>
        )}
        <LoadMore state={pending} />
      </Card>

      <Card aria-labelledby="access-now">
        <h2 id="access-now">{t('database.section.now')}</h2>
        <Loaded state={active}>
          {({ items }) => {
            const live = items.filter((g) => isActive(g, now))
            return (
              <List>
                {live.length === 0 && <ListEmpty>{t('database.empty.grants', { name })}</ListEmpty>}
                {live.map((g) => {
                  const kind = t('database.grant.kind', { kind: g.kind })
                  const agent = shownName(g.agent_display_name ?? t('actor.anAgent'))
                  return (
                    <ListRow key={g.id}>
                      <Grow>
                        <GrantAgent g={g} /> · <Badge tone="warning">{kind}</Badge>{' '}
                        {t('database.grant.until', { time: formatTime(g.expires_at), left: timeLeft(g.expires_at, now) })}
                        {(g.restore_point_id || (g.use_count != null && g.use_count > 0)) && (
                          <Text as="span" tone="muted" size="sm" block>
                            {[
                              g.restore_point_id
                                ? t('database.grant.restorePoint', { time: formatTime(g.restore_point_at ?? g.starts_at) })
                                : null,
                              g.use_count != null && g.use_count > 0 ? t('database.grant.usedCount', { n: g.use_count }) : null,
                            ]
                              .filter(Boolean)
                              .join(' · ')}
                          </Text>
                        )}
                      </Grow>
                      {(g.granted_by === meId || db.my_permissions?.change_schema) && (
                        <ConfirmButton
                          size="sm"
                          label={t('database.grant.end')}
                          ariaLabel={t('database.grant.endNamed', { kind, agent })}
                          title={t('database.grant.end.title', { kind: g.kind, agent })}
                          message={t('database.grant.end.message', { agent })}
                          confirmLabel={t('database.grant.end')}
                          danger
                          onConfirm={() => end(g)}
                        />
                      )}
                    </ListRow>
                  )
                })}
              </List>
            )
          }}
        </Loaded>
        <LoadMore state={active} />
      </Card>

      <Card aria-labelledby="access-earlier">
        <h2 id="access-earlier">{t('database.section.earlier')}</h2>
        <Loaded state={all}>
          {({ items }) => {
            const ended = items.filter((g) => !isActive(g, now))
            return (
              <List>
                {ended.length === 0 && <ListEmpty>{t('database.empty.earlier')}</ListEmpty>}
                {ended.map((g) => (
                  <ListRow key={g.id}>
                    <Grow>
                      <GrantAgent g={g} /> · {t('database.grant.kind', { kind: g.kind })}
                      <Text as="span" tone="muted" size="sm" block>
                        <EndedText g={g} />
                        {g.use_count != null && g.use_count > 0 && ` · ${t('database.grant.usedCount', { n: g.use_count })}`}
                      </Text>
                    </Grow>
                  </ListRow>
                ))}
              </List>
            )
          }}
        </Loaded>
        <LoadMore state={all} />
      </Card>

      <Card aria-labelledby="access-decided">
        <h2 id="access-decided">{t('database.section.decided')}</h2>
        <Loaded state={approvals}>
          {({ items }) => {
            const decided = items.filter((a) => a.status !== 'pending')
            return (
              <List>
                {decided.length === 0 && <ListEmpty>{t('database.empty.decided')}</ListEmpty>}
                {decided.map((a) => (
                  <ListRow key={a.id}>
                    <Grow>
                      <DecidedWhat a={a} />
                      <Text as="span" tone="muted" size="sm" block>
                        {a.decided_at
                          ? t('database.decided.by', {
                              name: a.decided_by_display_name ?? t('actor.someone'),
                              time: formatWhenInline(a.decided_at),
                            })
                          : formatDate(a.expires_at)}
                      </Text>
                    </Grow>
                    <Badge tone={statusTone[a.status]}>{t('database.request.status', { status: a.status })}</Badge>
                  </ListRow>
                ))}
              </List>
            )
          }}
        </Loaded>
        <LoadMore state={approvals} />
      </Card>
    </Stack>
  )
}

/** "Ended at 15:42", "Ended by Jonas Kask at 15:10" or "Claude Code gave it back at 15:10". */
function EndedText({ g }: { g: Grant }) {
  if (!g.revoked_at) return <>{t('database.grant.endedAt', { time: formatDate(g.expires_at) })}</>
  const time = formatDate(g.revoked_at)
  if (g.revoked_by?.kind === 'agent') return <>{t('database.grant.gaveBack', { agent: shownName(g.revoked_by.display_name ?? t('actor.anAgent')), time })}</>
  return <>{t('database.grant.endedBy', { name: shownName(g.revoked_by?.display_name ?? t('actor.someone')), time })}</>
}

/** The first words of a decided request: the statement (untrusted, as text), the migration or the grant. */
function DecidedWhat({ a }: { a: Approval }) {
  if (a.subject === 'grant' && a.grant_request)
    return <>{t('database.decided.grant', { kind: a.grant_request.kind, duration: durationText(a.grant_request.duration_minutes) })}</>
  if (a.subject === 'migration') return <>{t('database.decided.migration', { name: shownName(a.migration_name ?? '') })}</>
  // Hidden characters first become markers; a cut never splits a marker.
  const s = revealHidden(a.statement ?? '').replace(/\s+/g, ' ').trim()
  let cut = s.slice(0, 80)
  if (cut.lastIndexOf('\u27E8') > cut.lastIndexOf('\u27E9')) cut = cut.slice(0, cut.lastIndexOf('\u27E8'))
  return (
    <Text as="span" mono>
      {s.length > 80 ? `${cut}…` : s}
    </Text>
  )
}
