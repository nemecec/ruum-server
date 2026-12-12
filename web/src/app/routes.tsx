import { Navigate, Outlet, type RouteObject } from 'react-router'
import { OfflineBanner } from '../components/OfflineBanner'
import { ReloadNotice } from '../components/ReloadNotice'
import { ToastProvider } from '../ui'
import { AcceptInvitationPage } from '../pages/AcceptInvitation'
import { AccountPage } from '../pages/Account'
import { AdminLayout, AuditPage, InvitationsPage, LimitsPage, MembersPage, PolicyPage } from '../pages/admin/AdminPages'
import { AgentPage } from '../pages/agents/AgentPage'
import { AgentsPage } from '../pages/agents/AgentsPage'
import { AppPage } from '../pages/apps/AppPage'
import { AppsPage } from '../pages/apps/AppsPage'
import { DeploymentPage } from '../pages/apps/DeploymentPage'
import { ConnectAgentPage } from '../pages/agents/ConnectAgentPage'
import { DatabasePage } from '../pages/databases/DatabasePage'
import { ItemRoute } from '../pages/databases/ItemRoute'
import { FilesPage } from '../pages/files/FilesPage'
import { SearchPage } from '../pages/files/SearchPage'
import { SharedPage } from '../pages/files/SharedPage'
import { TrashPage } from '../pages/files/TrashPage'
import { IssuePage } from '../pages/issues/IssuePage'
import { IssuesPage } from '../pages/issues/IssuesPage'
import { NotFoundPage } from '../pages/NotFound'
import { OAuthConsentPage } from '../pages/OAuthConsent'
import { PlatformPage } from '../pages/platform/PlatformPage'
import { IssueRedirectPage } from '../pages/report/IssueRedirectPage'
import { ReceiptPage } from '../pages/report/ReceiptPage'
import { ReportPage } from '../pages/report/ReportPage'
import { ShareLinkPage } from '../pages/share/ShareLinkPage'
import { SignInPage } from '../pages/SignIn'
import { TemplatesPage } from '../pages/templates/TemplatesPage'
import { TemplateSetupPage } from '../pages/templates/TemplateSetupPage'
import { RequireSession } from './session'
import { AccountRedirect, HomeRedirect, SectionRedirect, TenantLayout } from './Shell'

/** All routes of the UI. `createBrowserRouter` uses them in the app, `createMemoryRouter` in tests. */
export const routes: RouteObject[] = [
  {
    element: (
      <ToastProvider>
        <OfflineBanner />
        <ReloadNotice />
        <Outlet />
      </ToastProvider>
    ),
    children: [
      { path: '/signin', element: <SignInPage /> },
      // A share link (`<public_url>/s#<token>`): no sign-in, the reduced shell.
      { path: '/s', element: <ShareLinkPage /> },
      // The report origin (`/report` and `/report/callback`, card U-4b): no sign-in, top-level window.
      {
        path: '/report',
        element: <ReportPage />,
        children: [{ path: 'callback', element: null }],
      },
      // A report receipt (`/r#<token>`, card U-4b): token stays in the fragment, no sign-in.
      { path: '/r', element: <ReceiptPage /> },
      {
        element: (
          <RequireSession>
            <Outlet />
          </RequireSession>
        ),
        children: [
          { index: true, element: <HomeRedirect /> },
          { path: 'account', element: <AccountRedirect /> },
          // The page links in the hints of `403 user_required` (decision 0003-7).
          { path: 'agents', element: <SectionRedirect to={['agents']} /> },
          { path: 'members', element: <SectionRedirect to={['admin', 'members']} /> },
          { path: 'audit', element: <SectionRedirect to={['admin', 'audit']} /> },
          { path: 'settings', element: <SectionRedirect to={['admin', 'policy']} /> },
          // The Ruum admin console (card ADMIN-1): the address in the staging steps.
          { path: 'platform', element: <SectionRedirect to={['platform']} /> },
          // A report confirmation link for a signed-in reporter who can see the issue (card U-4b).
          { path: 'issues/:issueId', element: <IssueRedirectPage /> },
          { path: 'oauth/consent', element: <OAuthConsentPage /> },
          { path: 'invitations/accept', element: <AcceptInvitationPage /> },
          {
            path: 't/:tenantId',
            element: <TenantLayout />,
            children: [
              { index: true, element: <Navigate to="files" replace /> },
              { path: 'files', element: <FilesPage /> },
              { path: 'files/:folderId', element: <FilesPage /> },
              { path: 'item/:nodeId', element: <ItemRoute /> },
              { path: 'databases/:nodeId', element: <DatabasePage tab="overview" /> },
              { path: 'databases/:nodeId/access', element: <DatabasePage tab="access" /> },
              { path: 'databases/:nodeId/backups', element: <DatabasePage tab="backups" /> },
              { path: 'shared', element: <SharedPage /> },
              { path: 'trash', element: <TrashPage /> },
              { path: 'search', element: <SearchPage /> },
              // Web apps (card UI-APPS, U-4c): the list, an app with its tabs, approvals (`review_url`), one preview or version.
              { path: 'apps', element: <AppsPage /> },
              { path: 'apps/:appId', element: <AppPage /> },
              { path: 'apps/:appId/approvals/:approvalId', element: <AppPage /> },
              { path: 'apps/:appId/versions/:deploymentId', element: <DeploymentPage /> },
              { path: 'apps/:appId/:tab', element: <AppPage /> },
              // Project templates and setup progress (cards L-2, U-4c).
              { path: 'templates', element: <TemplatesPage /> },
              { path: 'templates/setups/:setupId', element: <TemplateSetupPage /> },
              // Issues (card U-4a): space/folder list and board, and one issue page.
              { path: 'issues', element: <IssuesPage /> },
              { path: 'issues/:issueId', element: <IssuePage /> },
              { path: 'agents', element: <AgentsPage /> },
              { path: 'agents/connect', element: <ConnectAgentPage /> },
              { path: 'agents/:agentId', element: <AgentPage /> },
              { path: 'account', element: <AccountPage /> },
              // The Ruum admin console of platform admins (card ADMIN-1); it spans every space.
              { path: 'platform', element: <PlatformPage /> },
              {
                path: 'admin',
                element: <AdminLayout />,
                children: [
                  { index: true, element: <Navigate to="members" replace /> },
                  { path: 'members', element: <MembersPage /> },
                  { path: 'invitations', element: <InvitationsPage /> },
                  { path: 'policy', element: <PolicyPage /> },
                  { path: 'limits', element: <LimitsPage /> },
                  { path: 'audit', element: <AuditPage /> },
                ],
              },
              { path: '*', element: <NotFoundPage inShell /> },
            ],
          },
        ],
      },
      { path: '*', element: <NotFoundPage /> },
    ],
  },
]
