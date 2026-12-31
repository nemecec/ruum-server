// Database Backups tab (card D-4, U-4c; docs/ux/databases/screens.md S8):
// lists snapshot restore points, states clearly when point-in-time recovery is unavailable
// (`window: null`), lets editors create named restore points ("Name this moment"), and lets
// managers restore to a new database or in place with explicit confirmation.

import { useState, type FormEvent } from 'react'
import { useNavigate } from 'react-router'
import { RuumApiError } from '../../api/client'
import { usePagedApi } from '../../api/usePagedApi'
import { Actor } from '../../app/names'
import { formatDate, formatShortDate, formatWhen } from '../../components/format'
import { t } from '../../i18n'
import {
  Actions,
  Badge,
  Button,
  Card,
  Checkbox,
  Dialog,
  ErrorNote,
  Field,
  Fieldset,
  Grow,
  Indent,
  List,
  ListEmpty,
  ListRow,
  Loaded,
  LoadMore,
  Note,
  Radio,
  Row,
  Stack,
  Text,
  TextInput,
  Toolbar,
  useToast,
} from '../../ui'
import { createRestorePoint, listRestorePoints, restoreDatabase, type Database, type RestorePoint } from './api'
import { databasePath, shownName } from './helpers'

const NO_POINTS = { items: [] as RestorePoint[], next_cursor: null, window: null }

function restorePointTitle(rp: RestorePoint): string {
  if (rp.label) return shownName(rp.label)
  return t('database.backups.reason', { reason: rp.reason })
}

export function BackupsTab({
  db,
  tenantId,
  version,
  onChanged,
}: {
  db: Database
  tenantId: string
  version: number
  onChanged: () => void
}) {
  // SQLite has no restore points: the server answers the list with 409 `conflict`
  // (`restore_points_not_supported`), so the tab does not ask and shows only the note.
  const isSqlite = db.manifest.engine === 'sqlite'
  const points = usePagedApi(
    (cursor) => (isSqlite ? Promise.resolve(NO_POINTS) : listRestorePoints(tenantId, db.node.id, cursor)),
    [tenantId, db.node.id, version, isSqlite],
  )
  const [creating, setCreating] = useState(false)
  const [restoring, setRestoring] = useState<RestorePoint | null>(null)

  const canCreate = Boolean(db.my_permissions?.query_write) && !isSqlite
  const canRestore = Boolean(db.my_permissions?.change_schema) && !isSqlite
  const pitrWindow = points.firstPage?.window ?? null

  return (
    <Stack gap={4}>
      <Card aria-labelledby="db-backups-title">
        <Stack gap={4}>
          <Toolbar>
            <h2 id="db-backups-title">{t('database.tab.backups')}</h2>
            {canCreate && (
              <Actions>
                <Button variant="primary" onClick={() => setCreating(true)}>
                  {t('database.backups.nameMoment')}
                </Button>
              </Actions>
            )}
          </Toolbar>

          {isSqlite ? (
            <Note>{t('database.backups.sqliteUnsupported')}</Note>
          ) : pitrWindow ? (
            <Text tone="muted">{t('database.backups.since', { time: formatShortDate(pitrWindow.earliest) })}</Text>
          ) : (
            points.firstPage && <Note>{t('database.backups.noPitr')}</Note>
          )}

          {!isSqlite && (
            <>
              <Loaded state={points} skeleton={3}>
                {({ items }) => (
                  <List aria-label={t('database.backups.listLabel')}>
                    {items.length === 0 && <ListEmpty>{t('database.backups.empty')}</ListEmpty>}
                    {items.map((rp) => (
                      <ListRow key={rp.id}>
                        <Grow>
                          <Row gap={2}>
                            <Text as="span" weight="strong">
                              {restorePointTitle(rp)}
                            </Text>
                            <Badge>{t('database.backups.reasonBadge', { reason: rp.reason })}</Badge>
                          </Row>
                          <Text as="span" tone="muted" size="sm" block>
                            <span title={formatDate(rp.at)}>{formatShortDate(rp.at)}</span>
                            {' · '}
                            {formatWhen(rp.at)}
                            {' · '}
                            <Actor pair={rp.by} />
                          </Text>
                        </Grow>
                        {canRestore && (
                          <Button
                            size="sm"
                            aria-label={t('database.backups.restore.named', { when: formatShortDate(rp.at) })}
                            onClick={() => setRestoring(rp)}
                          >
                            {t('database.backups.restore')}
                          </Button>
                        )}
                      </ListRow>
                    ))}
                  </List>
                )}
              </Loaded>
              <LoadMore state={points} />
            </>
          )}

          <Text tone="muted" size="sm">
            {t('database.backups.retention')}
          </Text>
        </Stack>
      </Card>

      {creating && (
        <CreateRestorePointDialog
          db={db}
          tenantId={tenantId}
          onClose={() => setCreating(false)}
          onCreated={() => {
            setCreating(false)
            onChanged()
          }}
        />
      )}

      {restoring && (
        <RestoreDatabaseDialog
          db={db}
          tenantId={tenantId}
          point={restoring}
          onClose={() => setRestoring(null)}
          onRestored={() => {
            setRestoring(null)
            onChanged()
          }}
        />
      )}
    </Stack>
  )
}

function CreateRestorePointDialog({
  db,
  tenantId,
  onClose,
  onCreated,
}: {
  db: Database
  tenantId: string
  onClose: () => void
  onCreated: () => void
}) {
  const { toast } = useToast()
  const [label, setLabel] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>()

  async function submit(e: FormEvent) {
    e.preventDefault()
    const trimmed = label.trim()
    if (!trimmed) return
    setBusy(true)
    setError(undefined)
    try {
      await createRestorePoint(tenantId, db.node.id, trimmed)
      toast(t('database.backups.createdToast', { label: shownName(trimmed) }))
      onCreated()
    } catch (err) {
      setError(err)
      setBusy(false)
    }
  }

  return (
    <Dialog title={t('database.backups.nameMoment')} open onClose={() => !busy && onClose()}>
      <Stack as="form" gap={4} onSubmit={submit}>
        <Text tone="muted" size="sm">
          {t('database.backups.nameMomentHelp', { db: shownName(db.node.name) })}
        </Text>
        <Field label={t('database.backups.labelField')}>
          <TextInput
            required
            maxLength={200}
            value={label}
            disabled={busy}
            onChange={(e) => setLabel(e.target.value)}
            placeholder={t('database.backups.labelPlaceholder')}
          />
        </Field>
        <ErrorNote error={error} />
        <Actions>
          <Button onClick={onClose} disabled={busy}>
            {t('common.cancel')}
          </Button>
          <Button type="submit" variant="primary" busy={busy} disabled={busy || !label.trim()}>
            {t('database.backups.createButton')}
          </Button>
        </Actions>
      </Stack>
    </Dialog>
  )
}

function RestoreDatabaseDialog({
  db,
  tenantId,
  point,
  onClose,
  onRestored,
}: {
  db: Database
  tenantId: string
  point: RestorePoint
  onClose: () => void
  onRestored: () => void
}) {
  const { toast } = useToast()
  const navigate = useNavigate()
  const [target, setTarget] = useState<'new_node' | 'in_place'>('new_node')
  const [name, setName] = useState('')
  const [confirmedInPlace, setConfirmedInPlace] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>()

  const dbName = shownName(db.node.name)
  const canSubmit = !busy && (target === 'new_node' || confirmedInPlace)

  async function submit(e: FormEvent) {
    e.preventDefault()
    if (!canSubmit) return
    setBusy(true)
    setError(undefined)
    try {
      const res = await restoreDatabase(tenantId, db.node.id, {
        restore_point_id: point.id,
        target,
        ...(target === 'new_node' && name.trim() ? { name: name.trim() } : {}),
      })
      if (target === 'new_node') {
        toast(t('database.backups.restoredNewToast', { name: shownName(res.database.node.name) }))
        onRestored()
        navigate(databasePath(tenantId, res.database.node.id))
      } else {
        toast(t('database.backups.restoredInPlaceToast', { db: dbName }))
        onRestored()
      }
    } catch (err) {
      if (err instanceof RuumApiError && err.hint === 'point_in_time_not_available') {
        setError(new Error(t('database.backups.noPitr')))
      } else {
        setError(err)
      }
      setBusy(false)
    }
  }

  return (
    <Dialog title={t('database.backups.restoreTitle', { db: dbName })} open size="md" onClose={() => !busy && onClose()}>
      <Stack as="form" gap={4} onSubmit={submit}>
        <Text>
          {t('database.backups.restoreSummary', {
            point: restorePointTitle(point),
            when: formatShortDate(point.at),
          })}
        </Text>

        <Fieldset legend={t('database.backups.targetLegend')}>
          <Stack gap={2}>
            <Radio
              name="restore-target"
              checked={target === 'new_node'}
              disabled={busy}
              onChange={() => setTarget('new_node')}
              label={t('database.backups.targetNew')}
            />
            {target === 'new_node' && (
              <Indent>
                <Stack gap={2}>
                  <Text tone="muted" size="sm">
                    {t('database.backups.targetNewHelp', { db: dbName })}
                  </Text>
                  <Field label={t('database.backups.newNameLabel')} hint={t('database.backups.newNameHint')}>
                    <TextInput
                      maxLength={255}
                      value={name}
                      disabled={busy}
                      onChange={(e) => setName(e.target.value)}
                      placeholder={t('database.backups.newNamePlaceholder', { db: dbName })}
                    />
                  </Field>
                </Stack>
              </Indent>
            )}

            <Radio
              name="restore-target"
              checked={target === 'in_place'}
              disabled={busy}
              onChange={() => {
                setTarget('in_place')
                setConfirmedInPlace(false)
              }}
              label={t('database.backups.targetInPlace', { db: dbName })}
            />
            {target === 'in_place' && (
              <Indent>
                <Stack gap={3}>
                  <Note tone="warning">{t('database.backups.targetInPlaceWarn', { db: dbName })}</Note>
                  <Checkbox
                    checked={confirmedInPlace}
                    disabled={busy}
                    onChange={(e) => setConfirmedInPlace(e.target.checked)}
                    label={t('database.backups.confirmInPlace', { db: dbName })}
                  />
                </Stack>
              </Indent>
            )}
          </Stack>
        </Fieldset>

        <ErrorNote error={error} />

        <Actions>
          <Button onClick={onClose} disabled={busy}>
            {t('common.cancel')}
          </Button>
          <Button
            type="submit"
            variant={target === 'in_place' ? 'danger' : 'primary'}
            busy={busy}
            disabled={!canSubmit}
          >
            {target === 'in_place' ? t('database.backups.confirmReplaceButton') : t('database.backups.confirmNewButton')}
          </Button>
        </Actions>
      </Stack>
    </Dialog>
  )
}
