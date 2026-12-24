import { useRef, type ChangeEvent, type RefObject } from 'react'
import { t } from '../../i18n'
import { Actions, Button, FileInput, Menu, useNarrow, type MenuItem } from '../../ui'

/**
 * True when this browser can pick a folder (`webkitdirectory`). Where it cannot, the menu has no
 * "Folder..." item; a dropped folder still works.
 */
function canPickFolder(): boolean {
  if (typeof document === 'undefined') return false
  return 'webkitdirectory' in document.createElement('input')
}

/** Opens the picker of a hidden file input (from a menu item, in the person's click). */
function pick(input: RefObject<HTMLInputElement | null>) {
  input.current?.click()
}

/**
 * The action bar of a folder the person can change (design-system 4.0, rules R1 and R3): one
 * upload control and New folder, always in this order.
 *
 * - Desktop: [New ▾] (a project from a template, P-197), [New folder], [Upload ▾]: the primary
 *   last, on the right.
 * - Phone: [Upload ▾] alone, full width; New folder and the project are the last items of its menu.
 *
 * "Upload" is a menu button with "Files..." and "Folder..."; the hidden file inputs keep their
 * own names ("Upload files", "Upload a folder") for assistive technology and tests.
 */
export function UploadMenu(props: {
  onFiles: (e: ChangeEvent<HTMLInputElement>) => void
  onFolder: (e: ChangeEvent<HTMLInputElement>) => void
  onNewFolder: () => void
  /** Unset when the person may not make a project here. */
  onNewProject?: () => void
}) {
  const narrow = useNarrow()
  const filesInput = useRef<HTMLInputElement>(null)
  const folderInput = useRef<HTMLInputElement | null>(null)
  const project = props.onNewProject ? [{ label: t('templates.newProject'), onSelect: props.onNewProject }] : []
  const items: MenuItem[] = [
    { label: t('files.uploadMenu.files'), onSelect: () => pick(filesInput) },
    ...(canPickFolder() ? [{ label: t('files.uploadMenu.folder'), onSelect: () => pick(folderInput) }] : []),
    ...(narrow ? [{ label: t('files.newFolder'), onSelect: props.onNewFolder }, ...project] : []),
  ]
  const menu = (
    <Menu variant="primary" icon="upload" label={t('files.uploadMenu')} items={items} align={narrow ? 'start' : 'end'} fill={narrow} />
  )
  return (
    <>
      {narrow ? (
        menu
      ) : (
        <Actions>
          {project.length > 0 && <Menu label={t('files.newMenu')} items={project} />}
          <Button onClick={props.onNewFolder}>{t('files.newFolder')}</Button>
          {menu}
        </Actions>
      )}
      <FileInput ref={filesInput} multiple label={t('files.upload')} onChange={props.onFiles} />
      <FileInput
        ref={(el) => {
          folderInput.current = el
          // A folder picker; React has no prop for it.
          el?.setAttribute('webkitdirectory', '')
        }}
        multiple
        label={t('files.uploadFolder')}
        onChange={props.onFolder}
      />
    </>
  )
}
