// Checks for the shown-names static rule (scripts/check-shown-names.mjs, card NAMESHOW):
// the real web/src/ tree passes, and raw untrusted fields in display positions are caught.
import { describe, expect, it } from 'vitest'
import { checkShownNames, checkSource } from './check-shown-names.mjs'

describe('check-shown-names', () => {
  it('passes all checked files in web/src', () => {
    expect(checkShownNames()).toEqual([])
  })

  it('catches raw untrusted fields in JSX children, attributes, translations, toasts and document.title', () => {
    const sample = `
      function Page({ app, tenant, me, issue, domain }: any) {
        document.title = tenant.name
        toast(app.node.name)
        return (
          <div title={tenant.name} aria-label={me.user.display_name}>
            <h1>{app.node.name}</h1>
            <p>{t('x.y', { title: issue.content.title, host: domain.host })}</p>
            <Menu label={tenant.name} items={[{ label: tenant.name, onSelect: () => {} }]} />
          </div>
        )
      }
    `
    const problems = checkSource('sample.tsx', sample)
    expect(problems).toEqual(
      expect.arrayContaining([
        expect.stringContaining('tenant.name shown raw in document.title'),
        expect.stringContaining('app.node.name shown raw in toast()'),
        expect.stringContaining('tenant.name shown raw in prop title'),
        expect.stringContaining('me.user.display_name shown raw in prop aria-label'),
        expect.stringContaining('app.node.name shown raw as a JSX child'),
        expect.stringContaining('issue.content.title shown raw in t() value title'),
        expect.stringContaining('domain.host shown raw in t() value host'),
        expect.stringContaining('tenant.name shown raw in prop label'),
        expect.stringContaining('tenant.name shown raw in menu item label'),
      ]),
    )
    expect(problems).toHaveLength(9)
  })

  it('allows wrapped display values, non-display props, comparisons, API bodies and ignored lines', () => {
    const sample = `
      function Page({ app, tenant, me, issue, onSave }: any) {
        document.title = shownName(tenant.name)
        const same = app.node.name === tenant.name
        const save = () => onSave({ name: app.node.name, email: me.user.email })
        return (
          <div title={shownName(tenant.name)} aria-label={shownName(me.user.display_name)}>
            <h1>{shownName(app.node.name)}</h1>
            <p>{revealHidden(issue.content.body)}</p>
            <p>{issue.content.title ? t('x.y', { title: shownName(issue.content.title) }) : null}</p>
            <TextInput value={app.node.name} placeholder={shownName(tenant.name)} />
            <CopyField label={t('apps.address')} value={app.url} />
            <ErrorNote error={null} context={{ name: app.node.name, space: tenant.name }} />
            <KindIcon kind="file" name={app.node.name} />
            {/* shown-name-ignore: already formatted */}
            <span>{tenant.name}</span>
          </div>
        )
      }
    `
    expect(checkSource('ok.tsx', sample)).toEqual([])
  })
})
