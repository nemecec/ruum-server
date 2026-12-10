// The mock API for the component tests (Vitest runs in Node with jsdom).

import { setupServer } from 'msw/node'
import { appHandlers } from './apps'
import { handlers } from './handlers'
import { issueHandlers } from './issues'

// The app handlers first: the first of them seeds the apps, then issues, and passes every call on.
export const server = setupServer(...appHandlers, ...issueHandlers, ...handlers)
