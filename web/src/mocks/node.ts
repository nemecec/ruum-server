// The mock API for the component tests (Vitest runs in Node with jsdom).

import { setupServer } from 'msw/node'
import { appHandlers } from './apps'
import { handlers } from './handlers'
import { issueHandlers } from './issues'
import { reportHandlers } from './reports'
import { templateHandlers } from './templates'

// The app handlers first: the first of them seeds the apps, then issues, reports and templates, and passes every call on.
export const server = setupServer(...appHandlers, ...issueHandlers, ...reportHandlers, ...templateHandlers, ...handlers)
