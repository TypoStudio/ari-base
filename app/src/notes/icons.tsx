// The memo screen's icons: lucide glyphs, the set the theme draws its own from, for `<Icon icon={…} />`.
import { Pin, type LucideProps } from 'lucide-react'

export {
  Folder as FolderIcon,
  FolderOpen as FolderOpenIcon, // choosing another folder
  FolderX as FolderClearIcon,
  Import as ImportIcon, // bringing Markdown files in
  Pin as PinIcon,
  Plus as PlusIcon,
  Search as SearchIcon,
  SearchX as NoMatchIcon,
  StickyNote as NoteIcon,
  Trash2 as TrashIcon,
} from 'lucide-react'

/** The pin of a pinned note: filled. */
export function PinnedIcon(props: LucideProps) {
  return <Pin fill="currentColor" {...props} />
}
