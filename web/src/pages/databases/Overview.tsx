import { Link } from 'react-router'
import { useApi } from '../../api/useApi'
import { Actor } from '../../app/names'
import { formatBytes, formatDate, formatDay, formatShortDate, formatWhen } from '../../components/format'
import { t, tr } from '../../i18n'
import { Badge, Card, Fact, Facts, Grow, List, ListEmpty, ListRow, Loaded, Meter, Note, Stack, Text } from '../../ui'
import { listBranches, listMigrations, type Approval, type Database } from './api'
import { accessSentence, databasePath, shownName } from './helpers'
import { migrationResult } from './migrationResult'
import { RequestCard } from './RequestCard'

/** How many migrations and branches the Overview lists (journeys J8 step 4). */
const NEWEST = 5

/** The Overview tab (S2): what waits, the facts, the newest migrations and the branches. Read only. */
export function Overview(props: { db: Database; tenantId: string; waiting: Approval[]; onReview: (id: string) => void; version: number }) {
  const { db, tenantId } = props
  return (
    <Stack gap={5}>
      {props.waiting.length > 0 && (
        <Card aria-labelledby="db-waiting">
          <h2 id="db-waiting">{t('database.waiting')}</h2>
          <List>
            {props.waiting.map((a) => (
              <RequestCard key={a.id} a={a} dbName={db.node.name} onReview={props.onReview} />
            ))}
          </List>
        </Card>
      )}
      {db.unconfirmed_columns > 0 && <Note tone="warning">{t('database.unconfirmed', { n: db.unconfirmed_columns })}</Note>}
      <Facts>
        <Fact label={t('database.fact.size')}>
          <Stack gap={1}>
            <span>{t('database.size', { size: formatBytes(db.size_bytes), limit: formatBytes(db.limits.max_size_bytes) })}</span>
            <Meter value={db.size_bytes} max={db.limits.max_size_bytes} high={db.limits.max_size_bytes * 0.9} label={t('database.size.meter')} />
          </Stack>
        </Fact>
        <Fact label={t('database.fact.backups')}>
          {db.pitr_window ? t('database.backups.since', { time: formatShortDate(db.pitr_window.earliest) }) : t('database.backups.none')}
        </Fact>
        <Fact label={t('database.fact.access')}>{accessSentence(db)}</Fact>
        <Fact label={t('database.fact.created')}>
          {tr('database.created', { date: formatDay(db.node.created_at), who: <Actor pair={db.node.created_by} /> })}
        </Fact>
      </Facts>
      <Migrations db={db} tenantId={tenantId} version={props.version} />
      {!db.branch_of && <Branches db={db} tenantId={tenantId} version={props.version} />}
    </Stack>
  )
}

function Migrations({ db, tenantId, version }: { db: Database; tenantId: string; version: number }) {
  const migrations = useApi(() => listMigrations(tenantId, db.node.id, NEWEST), [tenantId, db.node.id, version])
  return (
    <Card aria-labelledby="db-migrations">
      <h2 id="db-migrations">{t('database.migrations')}</h2>
      <Loaded state={migrations}>
        {({ items }) => (
          <List>
            {items.length === 0 && <ListEmpty>{t('database.migrations.none')}</ListEmpty>}
            {items.map((m) => (
              <ListRow key={m.id}>
                <Grow>
                  <Text as="span" mono>
                    {shownName(m.name)}
                  </Text>{' '}
                  <Badge tone={m.status === 'failed' ? 'danger' : m.status === 'applied' ? 'success' : 'neutral'}>
                    {t('database.migration.status', { status: m.status })}
                  </Badge>
                  {m.closed_to_public?.length ? <Text as="span" size="sm" block>{migrationResult(m)}</Text> : null}
                  <Text as="span" tone="muted" size="sm" block>
                    <Actor pair={m.by} />
                  </Text>
                </Grow>
                <Text as="span" tone="muted" size="sm" title={formatDate(m.at)}>
                  {formatWhen(m.at)}
                </Text>
              </ListRow>
            ))}
          </List>
        )}
      </Loaded>
    </Card>
  )
}

function Branches({ db, tenantId, version }: { db: Database; tenantId: string; version: number }) {
  const branches = useApi(() => listBranches(tenantId, db.node.id, NEWEST), [tenantId, db.node.id, version])
  return (
    <Card aria-labelledby="db-branches">
      <h2 id="db-branches">{t('database.branches')}</h2>
      <Loaded state={branches}>
        {({ items }) => (
          <List>
            {items.length === 0 && <ListEmpty>{t('database.branches.none')}</ListEmpty>}
            {items.map((b) => (
              <ListRow key={b.node.id}>
                <Grow>
                  <Link to={databasePath(tenantId, b.node.id)}>{b.node.name}</Link>
                  <Text as="span" tone="muted" size="sm" block>
                    {t('database.data', { data: b.branch_data ?? 'masked' })} · <Actor pair={b.node.created_by} /> · {formatBytes(b.size_bytes)}
                  </Text>
                </Grow>
                <Text as="span" tone="muted" size="sm" title={formatDate(b.node.created_at)}>
                  {formatWhen(b.node.created_at)}
                </Text>
              </ListRow>
            ))}
          </List>
        )}
      </Loaded>
    </Card>
  )
}
