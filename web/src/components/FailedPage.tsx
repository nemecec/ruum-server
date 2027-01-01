import type { ReactNode } from 'react'
import { ErrorNote, PageBody } from '../ui'

/**
 * The page of one thing (an app, a database, a folder, an issue) whose first read failed: its
 * breadcrumbs, its title when the page knows it, and one note with "Try again" (design-system 4.14).
 */
export function FailedPage(props: { crumbs: ReactNode; title?: string; error: unknown; onRetry: () => void }) {
  return (
    <PageBody>
      {props.crumbs}
      {props.title && <h1>{props.title}</h1>}
      <ErrorNote error={props.error} onRetry={props.onRetry} />
    </PageBody>
  )
}
