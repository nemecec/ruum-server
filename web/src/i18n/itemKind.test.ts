// Messages name the kind of the items when the screen knows it (card ET-KIND, the person's
// decision of 2026-12-05): "3 files" / "3 faili", "2 folders" / "2 kausta", and "items" /
// "faili või kausta" only for a mix or an unknown kind. Every message with `itemKind` renders in
// English and Estonian for each kind.
import { describe, expect, it } from 'vitest'
import en from '../locales/en.json'
import et from '../locales/et.json'
import { makeIntl } from './intl'
import { itemKindOf, type ItemKind } from './itemKind'

type Values = Record<string, string | number>
const say = (lang: 'en' | 'et', key: string, values: Values) =>
  makeIntl(lang, (lang === 'en' ? en : et).messages).formatMessage({ id: key }, values) as string

describe('itemKindOf', () => {
  it('is file or folder when all items are of that kind, other for a mix or another kind', () => {
    expect(itemKindOf([{ kind: 'file' }])).toBe('file')
    expect(itemKindOf([{ kind: 'file' }, { kind: 'file' }])).toBe('file')
    expect(itemKindOf([{ kind: 'folder' }, { kind: 'folder' }])).toBe('folder')
    expect(itemKindOf([{ kind: 'file' }, { kind: 'folder' }])).toBe('other')
    expect(itemKindOf([{ kind: 'typed' }])).toBe('other')
    expect(itemKindOf([{ kind: 'link' }])).toBe('other')
    expect(itemKindOf([])).toBe('other')
  })
})

/** Counted messages: key, extra values, and the English and Estonian text for 3 of each kind. */
const counted: [string, Values, Record<ItemKind, [string, string]>][] = [
  ['files.selected', {}, {
    file: ['3 files selected', '3 faili valitud'],
    folder: ['3 folders selected', '3 kausta valitud'],
    other: ['3 items selected', '3 faili või kausta valitud'],
  }],
  ['files.moved', { folder: 'Arhiiv' }, {
    file: ['Moved 3 files to Arhiiv.', '3 faili on nüüd kaustas Arhiiv.'],
    folder: ['Moved 3 folders to Arhiiv.', '3 kausta on nüüd kaustas Arhiiv.'],
    other: ['Moved 3 items to Arhiiv.', '3 faili või kausta on nüüd kaustas Arhiiv.'],
  }],
  ['files.movedBack', {}, {
    file: ['Moved 3 files back.', '3 faili viidi tagasi.'],
    folder: ['Moved 3 folders back.', '3 kausta viidi tagasi.'],
    other: ['Moved 3 items back.', '3 faili või kausta viidi tagasi.'],
  }],
  ['files.restored', {}, {
    file: ['Restored 3 files.', '3 faili taastati.'],
    folder: ['Restored 3 folders.', '3 kausta taastati.'],
    other: ['Restored 3 items.', '3 faili või kausta taastati.'],
  }],
  ['files.trashed', {}, {
    file: ['Moved 3 files to the trash.', '3 faili viidi prügikasti.'],
    folder: ['Moved 3 folders to the trash.', '3 kausta viidi prügikasti.'],
    other: ['Moved 3 items to the trash.', '3 faili või kausta viidi prügikasti.'],
  }],
  ['files.trashApp.titleMany', {}, {
    file: ['Move 3 files to the trash?', 'Kas viia 3 valitud faili prügikasti?'],
    folder: ['Move 3 folders to the trash?', 'Kas viia 3 valitud kausta prügikasti?'],
    other: ['Move 3 items to the trash?', 'Kas viia 3 valitud faili või kausta prügikasti?'],
  }],
  ['move.title', {}, {
    file: ['Move 3 files', 'Teisalda 3 faili'],
    folder: ['Move 3 folders', 'Teisalda 3 kausta'],
    other: ['Move 3 items', 'Teisalda 3 faili või kausta'],
  }],
  ['conflict.title', {}, {
    file: ['3 files are already here', '3 faili on juba siin'],
    folder: ['3 folders are already here', '3 kausta on juba siin'],
    other: ['3 items are already here', '3 faili või kausta on juba siin'],
  }],
  ['conflict.question', {}, {
    file: ['What should Ruum do with all 3 files?', 'Mida teha kõigi 3 failiga?'],
    folder: ['What should Ruum do with all 3 folders?', 'Mida teha kõigi 3 kaustaga?'],
    other: ['What should Ruum do with all 3?', 'Mida teha kõigi 3 faili või kaustaga?'],
  }],
  ['trash.emptied', {}, {
    file: ['Deleted 3 files for good.', '3 faili kustutati jäädavalt.'],
    folder: ['Deleted 3 folders for good.', '3 kausta kustutati jäädavalt.'],
    other: ['Deleted 3 items for good.', '3 faili või kausta kustutati jäädavalt.'],
  }],
  ['trash.empty.confirm', {}, {
    file: ['Delete 3 files for good', 'Kustuta 3 faili jäädavalt'],
    folder: ['Delete 3 folders for good', 'Kustuta 3 kausta jäädavalt'],
    other: ['Delete 3 items for good', 'Kustuta 3 faili või kausta jäädavalt'],
  }],
  ['trash.empty.title', {}, {
    file: ['Delete 3 files for good?', 'Kas kustutada 3 faili jäädavalt?'],
    folder: ['Delete 3 folders for good?', 'Kas kustutada 3 kausta jäädavalt?'],
    other: ['Delete 3 items for good?', 'Kas kustutada 3 faili või kausta jäädavalt?'],
  }],
]

const kinds: ItemKind[] = ['file', 'folder', 'other']

describe('counted messages name the kind (en and et)', () => {
  for (const [key, extra, texts] of counted) {
    it.each(kinds)(`${key}: %s`, (kind) => {
      expect(say('en', key, { ...extra, n: 3, itemKind: kind })).toBe(texts[kind][0])
      expect(say('et', key, { ...extra, n: 3, itemKind: kind })).toBe(texts[kind][1])
    })
  }

  it('takes the nominative after 1 in Estonian', () => {
    expect(say('et', 'files.selected', { n: 1, itemKind: 'file' })).toBe('1 fail valitud')
    expect(say('et', 'files.selected', { n: 1, itemKind: 'folder' })).toBe('1 kaust valitud')
    expect(say('en', 'files.selected', { n: 1, itemKind: 'folder' })).toBe('1 folder selected')
  })
})

describe('messages about one item name its kind (en and et)', () => {
  const one: [string, Values, Record<ItemKind, [string, string]>][] = [
    ['error.name_taken.named', { name: 'Plaan' }, {
      file: ["There's already a file called Plaan here. Pick another name.", 'Siin on juba fail nimega Plaan. Vali teine nimi.'],
      folder: ["There's already a folder called Plaan here. Pick another name.", 'Siin on juba kaust nimega Plaan. Vali teine nimi.'],
      other: ["There's already an item called Plaan here. Pick another name.", 'Siin on juba fail või kaust nimega Plaan. Vali teine nimi.'],
    }],
    ['error.name_taken', {}, {
      file: ["There's already a file with this name here. Pick another name.", 'Siin on juba sama nimega fail. Vali teine nimi.'],
      folder: ["There's already a folder with this name here. Pick another name.", 'Siin on juba sama nimega kaust. Vali teine nimi.'],
      other: ["There's already an item with this name here. Pick another name.", 'Siin on juba sama nimega fail või kaust. Vali teine nimi.'],
    }],
    ['error.not_found', {}, {
      file: ["This file isn't here any more. Someone may have moved or deleted it.", 'Seda faili pole siin enam. Võib-olla keegi teisaldas või kustutas selle.'],
      folder: ["This folder isn't here any more. Someone may have moved or deleted it.", 'Seda kausta pole siin enam. Võib-olla keegi teisaldas või kustutas selle.'],
      other: ["This item isn't here any more. Someone may have moved or deleted it.", 'Seda faili või kausta pole siin enam. Võib-olla keegi teisaldas või kustutas selle.'],
    }],
    ['error.version_mismatch', { hasName: 'yes', name: 'Plaan' }, {
      file: ['Someone else changed Plaan a moment ago. Refresh to see their change.', 'Keegi teine muutis faili Plaan hetk tagasi. Värskenda, et näha tema muudatust.'],
      folder: ['Someone else changed Plaan a moment ago. Refresh to see their change.', 'Keegi teine muutis kausta Plaan hetk tagasi. Värskenda, et näha tema muudatust.'],
      other: ['Someone else changed Plaan a moment ago. Refresh to see their change.', 'Keegi teine muutis faili või kausta Plaan hetk tagasi. Värskenda, et näha tema muudatust.'],
    }],
    ['error.version_mismatch', { hasName: 'no', name: '' }, {
      file: ['Someone else changed this file a moment ago. Refresh to see their change.', 'Keegi teine muutis seda faili hetk tagasi. Värskenda, et näha tema muudatust.'],
      folder: ['Someone else changed this folder a moment ago. Refresh to see their change.', 'Keegi teine muutis seda kausta hetk tagasi. Värskenda, et näha tema muudatust.'],
      other: ['Someone else changed this item a moment ago. Refresh to see their change.', 'Keegi teine muutis seda faili või kausta hetk tagasi. Värskenda, et näha tema muudatust.'],
    }],
    ['share.add.inSpace', { name: 'Grace', space: 'Tiim', item: 'Plaan' }, {
      file: ['Grace is in Tiim. They find Plaan under Shared with me; Ruum sends no email for this.', 'Grace on ruumis Tiim. Faili Plaan leiab ta jaotisest „Minuga jagatud“; selle kohta e-kirja ei saadeta.'],
      folder: ['Grace is in Tiim. They find Plaan under Shared with me; Ruum sends no email for this.', 'Grace on ruumis Tiim. Kausta Plaan leiab ta jaotisest „Minuga jagatud“; selle kohta e-kirja ei saadeta.'],
      other: ['Grace is in Tiim. They find Plaan under Shared with me; Ruum sends no email for this.', 'Grace on ruumis Tiim. Faili või kausta Plaan leiab ta jaotisest „Minuga jagatud“; selle kohta e-kirja ei saadeta.'],
    }],
    ['share.add.outside', { email: 'ann@example.com', space: 'Tiim', personal: 'no', item: 'Plaan' }, {
      file: ["ann@example.com isn't in Tiim. To open Plaan, they join it as a guest.", 'Aadress ann@example.com ei kuulu ruumi Tiim. Faili Plaan avamiseks liitub ta külalisena.'],
      folder: ["ann@example.com isn't in Tiim. To open Plaan, they join it as a guest.", 'Aadress ann@example.com ei kuulu ruumi Tiim. Kausta Plaan avamiseks liitub ta külalisena.'],
      other: ["ann@example.com isn't in Tiim. To open Plaan, they join it as a guest.", 'Aadress ann@example.com ei kuulu ruumi Tiim. Faili või kausta Plaan avamiseks liitub ta külalisena.'],
    }],
  ]
  for (const [key, extra, texts] of one) {
    it.each(kinds)(`${key} (${Object.values(extra).join(', ') || 'no values'}): %s`, (kind) => {
      expect(say('en', key, { ...extra, itemKind: kind })).toBe(texts[kind][0])
      expect(say('et', key, { ...extra, itemKind: kind })).toBe(texts[kind][1])
    })
  }

  it('share.add.useLink names the kind in Estonian and keeps the button', () => {
    const tag = { button: (c: string[]) => `[${c.join('')}]` }
    const rich = (lang: 'en' | 'et', kind: ItemKind) => {
      const out: unknown = makeIntl(lang, (lang === 'en' ? en : et).messages).formatMessage({ id: 'share.add.useLink' }, { item: 'Plaan', itemKind: kind, ...tag })
      return Array.isArray(out) ? out.join('') : String(out)
    }
    expect(rich('en', 'folder')).toBe(
      'Rather not have them create an account? [Use a link instead] and send it to them yourself: anyone with the link can open Plaan without signing in.',
    )
    expect(rich('et', 'file')).toContain('saab faili Plaan avada')
    expect(rich('et', 'folder')).toContain('saab kausta Plaan avada')
    expect(rich('et', 'other')).toContain('saab faili või kausta Plaan avada')
    expect(rich('et', 'other')).toContain('[Kasuta hoopis linki]')
  })
})
