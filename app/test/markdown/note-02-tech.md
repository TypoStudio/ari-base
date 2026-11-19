# Build notes

Run `yarn verify` before pushing. Use ``git log --format=`%h` `` for short hashes.

## Config

| Key | Default | Notes |
| :-- | :-----: | ----: |
| `port` | 1420 | dev only |
| timeout | 30s | per call |

```ts
export function add(a: number, b: number): number {
  return a + b // keep it simple
}
```

~~~sh
$ yarn tauri dev
~~~

See the [design doc][design] and [the manual](./manual.md "Manual").
EDITME is the paragraph we edit in this note.

![diagram](./diagram.png)

Escaped: \*not em\*, 2 \* 3, path\_with\_underscores, \`not code\`.

[design]: https://example.com/design
