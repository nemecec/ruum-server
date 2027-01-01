import { createContext, useContext, useLayoutEffect } from 'react'

/** An item of the navigation that a page outside its address can belong to. */
export type NavPlace = 'files' | 'shared' | 'apps'

export const NavPlaceContext = createContext<(place: NavPlace | null) => void>(() => undefined)

/**
 * Marks `place` as the current item of the navigation while the page is open (card UXWALK2): for a
 * page whose address is not under that item (a database, an item, an issue). `null` marks nothing.
 */
export function useNavPlace(place: NavPlace | null): void {
  const mark = useContext(NavPlaceContext)
  useLayoutEffect(() => {
    mark(place)
    return () => mark(null)
  }, [mark, place])
}
