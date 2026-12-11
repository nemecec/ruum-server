// The mock templates follow the contract (card U-4c review): each mock `manifest` is a valid
// `template.yaml` of contracts/manifests/template.schema.json, so the screens read the same shape
// as from the real server (an object of placeholders, a `setup` list).
import Ajv2020 from 'ajv/dist/2020'
import { describe, expect, it } from 'vitest'
import schemaText from '../../../contracts/manifests/template.schema.json?raw'
import { GALLERY_TEMPLATES } from '../mocks/issues'
import { projectTemplateManifests } from '../mocks/templates'

const ajv = new Ajv2020({ strict: false, allErrors: true })
const validate = ajv.compile(JSON.parse(schemaText) as object)

describe('mock template manifests', () => {
  it('are valid template.yaml files', () => {
    const manifests = [...GALLERY_TEMPLATES.map((tpl) => tpl.manifest), ...projectTemplateManifests()]
    expect(manifests.length).toBeGreaterThan(4)
    for (const m of manifests) {
      const ok = validate(m)
      expect({ name: m.name, errors: ok ? null : validate.errors }).toEqual({ name: m.name, errors: null })
    }
  })
})
