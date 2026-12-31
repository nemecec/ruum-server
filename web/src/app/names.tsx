// Names of people and agents for the IDs in API answers. The server fills `display_name` and
// `on_behalf_of_display_name` in every answer (contract need C-7, decision 0003-5); the UI uses
// them first. Only when a name is missing (an older server) does it look the ID up in what the
// person may list: the members of the space (members and up) and the agents (their own; admins:
// all). The UI never shows an ID in their place.

import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { client, unwrap } from '../api/client'
import { actorLabel, NamesContext, useNames, type ActorLike, type AgentInfo, type Names, type Person } from './useNames'
import { AgentName } from '../ui'
import { t } from '../i18n'

/** The names of one space. */
type Book = { tenantId: string | null; people: Record<string, Person>; agents: Record<string, AgentInfo> }

/**
 * Loads the names of a space: members (if the person may list them) and agents. What it knows
 * belongs to that space: another space starts with nothing, and an answer or a `learn` of the space
 * before is dropped.
 */
export function NamesProvider(props: {
  tenantId: string | null
  canListMembers: boolean
  me: { id: string; name: string; email: string }
  children: ReactNode
}) {
  const { tenantId, canListMembers, me } = props
  const [book, setBook] = useState<Book>({ tenantId, people: {}, agents: {} })
  // Set while rendering, so nothing below ever renders with the names of the space before.
  if (book.tenantId !== tenantId) setBook({ tenantId, people: {}, agents: {} })
  const { people, agents } = book
  const change = useCallback(
    (patch: (b: Book) => Partial<Book>) => setBook((b) => (b.tenantId === tenantId ? { ...b, ...patch(b) } : b)),
    [tenantId],
  )
  // An ID that is not in the lists (an agent or a member added since they loaded) loads them
  // again, once per ID.
  const [tick, setTick] = useState(0)
  const asked = useRef({ tenantId, ids: new Set<string>() })
  const ask = useCallback(
    (id: string) => {
      if (asked.current.tenantId !== tenantId) asked.current = { tenantId, ids: new Set() }
      const { ids } = asked.current
      if (ids.has(id) || ids.size > 200) return
      ids.add(id)
      setTimeout(() => setTick((t) => t + 1), 0)
    },
    [tenantId],
  )

  useEffect(() => {
    if (!tenantId) return
    let active = true
    const header = { 'Ruum-Tenant': tenantId }
    if (canListMembers) {
      void collect((cursor) =>
        unwrap(
          client.GET('/v1/tenants/{tenant_id}/members', { params: { path: { tenant_id: tenantId }, query: cursor ? { cursor } : {} } }),
        ),
      )
        .then((items) => {
          if (active)
            change((b) => ({ people: { ...b.people, ...Object.fromEntries(items.map((m) => [m.user_id, { name: m.display_name, email: m.email }])) } }))
        })
        .catch(() => {})
    }
    void collect((cursor) => unwrap(client.GET('/v1/agents', { params: { query: cursor ? { cursor } : {}, header } })))
      .then((items) => {
        if (active) change(() => ({ agents: Object.fromEntries(items.map((a) => [a.id, { name: a.name, ownerId: a.owner_id }])) }))
      })
      .catch(() => {})
    return () => {
      active = false
    }
  }, [tenantId, canListMembers, tick, change])

  const learn = useCallback(
    (id: string, person: Person) =>
      setBook((b) => {
        const known = b.people[id]
        if (b.tenantId !== tenantId || (known?.name === person.name && known?.email === person.email)) return b
        return { ...b, people: { ...b.people, [id]: { ...known, ...person } } }
      }),
    [tenantId],
  )

  const value = useMemo<Names>(
    () => ({
      person: (id) => {
        if (!id) return undefined
        if (id === me.id) return { name: me.name, email: me.email }
        if (!people[id] && canListMembers) ask(id)
        return people[id]
      },
      agent: (id) => {
        if (!agents[id]) ask(id)
        return agents[id]
      },
      learn,
    }),
    [people, agents, me.id, me.name, me.email, learn, ask, canListMembers],
  )
  return <NamesContext.Provider value={value}>{props.children}</NamesContext.Provider>
}

async function collect<T>(load: (cursor: string | undefined) => Promise<{ items: T[]; next_cursor?: string | null }>): Promise<T[]> {
  const all: T[] = []
  let cursor: string | undefined
  for (let i = 0; i < 10; i++) {
    const page = await load(cursor)
    all.push(...page.items)
    if (!page.next_cursor) break
    cursor = page.next_cursor
  }
  return all
}

/** Who did a change, with the agent mark for agents ("Claude Code (agent of Ann)"). */
export function Actor({ pair }: { pair: ActorLike }) {
  const names = useNames()
  const { text, agent } = actorLabel(names, pair.actor, pair.on_behalf_of, pair.on_behalf_of_display_name)
  if (!agent) return <span>{text}</span>
  return <AgentName srText={t('actor.agentSr')}>{text}</AgentName>
}
