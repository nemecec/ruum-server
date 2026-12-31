import { expect, it } from 'vitest'
import { safeHref } from './links'

it('gives a link target only for http and https', () => {
  expect(safeHref('https://files.example/a?b=c')).toBe('https://files.example/a?b=c')
  expect(safeHref('http://localhost:8080/a')).toBe('http://localhost:8080/a')
  for (const url of ['javascript:alert(1)', ' JavaScript:alert(1)', 'data:text/html,x', 'blob:https://a.example/1', 'file:///etc', '//a.example', '/a', '', null, undefined]) {
    expect(safeHref(url)).toBeUndefined()
  }
})
