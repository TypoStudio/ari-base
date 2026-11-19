// Astryx buttons in this package's dense places (the header bar, list rows, the footer's strips and
// the permission box) are drawn at the small text size, and a destructive choice in the theme's error
// colour. Both go through the button's own `style` prop: nothing here styles an Astryx class.
export const SMALL = { fontSize: 'var(--font-size-sm)' } as const
export const SMALL_DANGER = { ...SMALL, color: 'var(--color-text-error)' } as const
