// "Add a way to sign in" (card A-34, design 4.2.1) in a real browser on a phone of 360 px, in both
// languages: the account page, the real server and the real Zitadel login. A second Zitadel user
// stands in for the second provider: for Ruum, both are one more subject of the issuer.
import { execFileSync } from 'node:child_process'
import crypto from 'node:crypto'
import { expect, test, type Page } from '@playwright/test'
import { api, waitForMail } from './support/app.ts'
import { env } from './support/env.ts'
import { createUser } from './support/zitadel.ts'

const databaseUrl = process.env.RUUM_E2E_DATABASE_URL

interface Person {
  email: string
  password: string
}

const TEXTS = {
  en: {
    methods: 'Sign-in methods',
    keepOne: 'Keep at least one way to sign in. Add another one before removing this one.',
    add: 'Add a way to sign in',
    passkey: 'Add a passkey',
    added: 'Added the new way to sign in.',
    already: 'This way to sign in is already linked to your account.',
    taken: 'Sign-in method already used',
    cancelled: 'Adding sign-in method cancelled',
    back: 'Back to account',
    remove: (name: string) => `Remove sign-in method ${name}`,
    removeTitle: 'Remove this sign-in method?',
    newAccount: "It doesn't come back to this account by itself. Anyone who signs in with it later usually gets a new, empty account.",
    lost: (email: string) => `This account stops holding the address ${email}. New shares and invitations to that address won't reach it.`,
    confirm: 'Remove sign-in method',
    removed: 'Removed the sign-in method.',
    old: 'For your security, sign in again before changing your ways to sign in.',
    again: 'Sign in again',
  },
  et: {
    methods: 'Sisselogimisviisid',
    keepOne: 'Säilita vähemalt üks sisselogimisviis. Lisa enne selle eemaldamist veel üks.',
    add: 'Lisa sisselogimisviis',
    passkey: 'Lisa pääsuvõti',
    added: 'Uus sisselogimisviis on lisatud.',
    already: 'See sisselogimisviis on juba sinu kontoga seotud.',
    taken: 'Sisselogimisviis on juba kasutusel',
    cancelled: 'Sisselogimisviisi lisamine katkestati',
    back: 'Tagasi kontole',
    remove: (name: string) => `Eemalda sisselogimisviis ${name}`,
    removeTitle: 'Kas eemaldada see sisselogimisviis?',
    newAccount: 'See ei tule ise sellele kontole tagasi. Kes sellega hiljem sisse logib, saab tavaliselt uue tühja konto.',
    lost: (email: string) => `See konto ei hoia enam aadressi ${email}. Uued jagamised ja kutsed sellele aadressile siia ei jõua.`,
    confirm: 'Eemalda sisselogimisviis',
    removed: 'Sisselogimisviis on eemaldatud.',
    old: 'Turvalisuse huvides logi enne sisselogimisviiside muutmist uuesti sisse.',
    again: 'Logi uuesti sisse',
  },
} as const

const home = new URL(env.webUrl).origin

/** Fills the Zitadel login of `who` and waits until the browser is back at Ruum. */
async function zitadelLogin(page: Page, who: Person) {
  await page.locator('#loginName').fill(who.email)
  await page.locator('#submit-button').click()
  await page.locator('#password').fill(who.password)
  await page.locator('#submit-button').click()
  await backAtRuum(page)
}

/** Skips the question for a second factor, which Zitadel asks once. */
async function backAtRuum(page: Page) {
  const skip = page.locator('button[name="skip"]')
  const back = (u: URL) => u.origin === home && !u.pathname.startsWith('/signin')
  await Promise.race([
    skip.waitFor({ state: 'visible', timeout: 15_000 }).then(() => skip.click()).catch(() => {}),
    page.waitForURL(back, { timeout: 15_000 }).catch(() => {}),
  ])
  await page.waitForURL(back, { timeout: 15_000 })
}

/** Nothing on the page is wider than the phone. */
async function fits(page: Page) {
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(360)
}

test.describe('ways to sign in, 360 px', () => {
  test.use({ viewport: { width: 360, height: 740 } })

  for (const language of ['en', 'et'] as const) {
    test(`add, already linked, of somebody else, cancel, remove and an old session (${language})`, async ({ page, browser, baseURL }) => {
      test.skip(!databaseUrl, 'needs the database of scripts/e2e_browser.sh')
      test.setTimeout(240_000)
      const tx = TEXTS[language]
      const run = `${language}-${crypto.randomBytes(3).toString('hex')}`
      const person = async (name: string): Promise<Person> => {
        const p = { email: `${name}-${run}@example.test`, password: `Aa1!${crypto.randomBytes(12).toString('hex')}` }
        await createUser({ ...p, givenName: name, familyName: run })
        return p
      }
      const [owner, second, somebody] = [await person('owner'), await person('second'), await person('somebody')]

      // Somebody else has an account of their own.
      const context = await browser.newContext({ baseURL })
      const theirs = await context.newPage()
      await theirs.goto('/v1/auth/login?return_to=%2Faccount')
      await zitadelLogin(theirs, somebody)
      await context.close()

      await page.goto('/v1/auth/login?return_to=%2Faccount')
      await zitadelLogin(page, owner)
      expect((await api(page, 'PATCH', '/v1/me/preferences', { body: { locale: language } })).status).toBe(200)
      await page.goto('/account')
      const methods = page.getByRole('region', { name: tx.methods })
      await expect(methods.getByText(tx.keepOne)).toBeVisible()
      await expect(methods.getByRole('button', { name: tx.remove(owner.email) })).toHaveCount(0)
      await fits(page)

      const startLink = async () => {
        await methods.getByRole('button', { name: tx.add }).click()
        const dialog = page.getByRole('dialog', { name: tx.add })
        await fits(page)
        await dialog.getByRole('button', { name: tx.passkey }).click()
      }
      /** Zitadel knows the owner, and still lets the person choose. */
      const otherUser = async () => {
        await page.waitForURL(/\/ui\/login\//)
        await page.locator('button[name="userID"][value="0"]').click()
      }

      // Add.
      await startLink()
      await otherUser()
      await zitadelLogin(page, second)
      await expect(page).toHaveURL(/\/t\/[0-9a-f-]{36}\/account$/)
      await expect(page.getByText(tx.added)).toBeVisible()
      await expect(methods.getByRole('button', { name: tx.remove(second.email) })).toBeVisible()
      await fits(page)
      const mail = await waitForMail(owner.email, 30_000, 'A new way to sign in was added')
      expect(mail.text).not.toContain(second.email)

      // The same one again.
      await startLink()
      await page.waitForURL(/\/ui\/login\//)
      await page.getByRole('button', { name: new RegExp(second.email) }).click()
      await backAtRuum(page)
      await expect(page.getByText(tx.already)).toBeVisible()

      // One that belongs to somebody else.
      await startLink()
      await otherUser()
      await zitadelLogin(page, somebody)
      await expect(page.getByRole('heading', { name: tx.taken })).toBeVisible()
      await expect(page.getByText(somebody.email)).toHaveCount(0)
      await fits(page)
      await page.getByRole('link', { name: tx.back }).click()
      await expect(methods.getByRole('button', { name: tx.remove(second.email) })).toBeVisible()

      // The person stops at the provider (Zitadel's login has no button for it: the redirect that the
      // protocol has for it takes its place).
      await page.route(/\/oauth\/v2\/authorize/, async (route) => {
        const state = new URL(route.request().url()).searchParams.get('state') ?? ''
        const q = new URLSearchParams({ error: 'access_denied', state })
        await route.fulfill({ status: 302, headers: { location: `${home}/v1/auth/callback?${q}` } })
      })
      await startLink()
      await expect(page.getByRole('heading', { name: tx.cancelled })).toBeVisible()
      await fits(page)
      await page.unroute(/\/oauth\/v2\/authorize/)
      await page.getByRole('link', { name: tx.back }).click()

      // Remove the first way: the account loses its address with it.
      await methods.getByRole('button', { name: tx.remove(owner.email) }).click()
      const dialog = page.getByRole('dialog', { name: tx.removeTitle })
      await expect(dialog.getByText(tx.lost(owner.email))).toBeVisible()
      await expect(dialog.getByText(tx.newAccount)).toBeVisible()
      await fits(page)
      await dialog.getByRole('button', { name: tx.confirm }).click()
      await expect(page.getByText(tx.removed)).toBeVisible()
      await expect(methods.getByText(tx.keepOne)).toBeVisible()
      // The notice goes to the address from before the removal too.
      await waitForMail(owner.email, 30_000, 'A way to sign in was removed')
      const me = await api<{ user: { id: string } }>(page, 'GET', '/v1/me')
      expect(me.status, 'this device stays signed in').toBe(200)

      // The removed way opens a new account.
      const later = await browser.newContext({ baseURL })
      const again = await later.newPage()
      await again.goto('/v1/auth/login?return_to=%2Faccount')
      await zitadelLogin(again, owner)
      const other = await api<{ user: { id: string } }>(again, 'GET', '/v1/me')
      expect(other.status).toBe(200)
      expect(other.body.user.id).not.toBe(me.body.user.id)
      await later.close()

      // A session of 11 minutes.
      const sql = `update sessions set created_at = created_at - interval '11 minutes' where user_id = '${me.body.user.id}' and ended_at is null`
      const steps = ['begin', "set local ruum.system = 'on'", sql, 'commit'].flatMap((c) => ['-c', c])
      expect(execFileSync('psql', [databaseUrl ?? '', '-v', 'ON_ERROR_STOP=1', ...steps], { encoding: 'utf8' })).toContain('UPDATE 1')
      await startLink()
      await expect(page.getByRole('alert').getByText(tx.old)).toBeVisible()
      await expect(page.getByRole('link', { name: tx.again })).toHaveAttribute('href', /^\/v1\/auth\/login\?return_to=%2Faccount/)
      await fits(page)
    })
  }
})
