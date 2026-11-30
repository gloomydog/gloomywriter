# Gloomywriter

A lightweight live Markdown / HTML editor. Edit on the left, preview on the right.
Built with Rust + [wry](https://github.com/tauri-apps/wry), using the OS WebView
(WebKitGTK on Linux, WebView2 on Windows, WKWebView on macOS), so no browser engine is bundled.

## Features

- Live preview for **Markdown** (CommonMark + tables, task lists, footnotes, strikethrough,
  rendered by `pulldown-cmark`) and **HTML** (full documents, CSS and JS run like in a browser,
  embedded `data:` images included)
- Show/hide the preview pane: Editor only / Split / Preview only, with a draggable divider
- New / Open (import) / Save / Save As / Export HTML (standalone file with styles) /
  Export PDF (A4, no dialog; Linux) / Print
- Recent files menu; the last file is reopened on start (can be turned off in Options);
  window size and position are remembered
- Paste an image (e.g. a screenshot): it is saved as `images/<name>-N.png` next to the
  document and a link is inserted
- Drag and drop a file onto the window to open it, or pass it on the command line: `gloomywriter notes.md`
- Relative images and stylesheets next to the open file show up in the preview
- Editor based on [CodeMirror 6](https://codemirror.net/): syntax highlighting for HTML
  (including embedded CSS/JS) and Markdown, undo/redo history, bracket matching
- Find & Replace, scroll sync, line wrap, light/dark theme, zoom (editor and preview)
- Markdown list and quote continuation on Enter, Tab/Shift+Tab to indent and outdent
- Unsaved-change prompts on New, Open and window close

Large embedded `data:...;base64,...` strings are folded in the editor into small chips
such as `⟦image/png;base64 · 3.7 MB⟧`, which keeps loading, typing and highlighting fast.
They are expanded again for the preview, saving, export and copy, so files are written unchanged.
Deleting a chip deletes that embedded data.

Only the changed blocks of the Markdown preview are updated, so images don't reload and
large documents stay responsive. The preview is unloaded while hidden (Editor only).

## Keeping your files safe

- **Encoding and line endings are preserved.** Files are decoded by BOM, then UTF-8, then a
  statistical guess (Shift_JIS, EUC-JP, ISO-2022-JP, windows-125x, GBK, Big5, ...), and saved
  back in the same encoding, with the same BOM and line endings (LF / CRLF / CR). Both are
  shown in the status bar and can be changed there. If a character can't be represented in
  the file's encoding, you are asked before anything is written (or offered UTF-8).
- **Atomic saves.** Files are written to a temporary file in the same folder, flushed to disk
  and then renamed over the original, so a crash or a full disk never leaves a half-written
  file. Permissions are kept.
- **Changes by other programs are detected** (on focus and every 2 s). An unmodified document
  is reloaded automatically; with unsaved edits you choose between reloading and keeping your
  version. Saving never silently overwrites outside changes, and autosave skips instead of asking.
- **Crash recovery.** While a document has unsaved changes, a copy is kept in
  `~/.local/share/gloomywriter/recovery/`. After a crash or power loss you are offered to recover it
  on the next start.

## Build on Arch Linux

```sh
sudo pacman -S --needed rust webkit2gtk-4.1 gtk3 base-devel
cargo build --release
./target/release/gloomywriter [file]
```

`--release` skips LTO for quick rebuilds. For the smallest/fastest binary use
`cargo build --profile dist` (slow, whole-program LTO; output in `target/dist/`).

Or install it as a package (adds a desktop entry):

```sh
cd packaging/arch
makepkg -si
```

### Troubleshooting (Linux)

If the window stays blank or flickers (common on NVIDIA and some Wayland setups), run it with:

```sh
WEBKIT_DISABLE_DMABUF_RENDERER=1 gloomywriter
```

## Keyboard shortcuts

### Files & view

| Keys | Action |
|---|---|
| Ctrl+N / Ctrl+O | New / Open |
| Ctrl+S / Ctrl+Shift+S | Save / Save As |
| Ctrl+E / Ctrl+Shift+E | Export HTML / Export PDF |
| Ctrl+P | Print (Markdown) |
| Ctrl+\\ | Show / hide preview |
| Ctrl+1 / 2 / 3 | Editor only / Split / Preview only |
| Ctrl+Z / Ctrl+Y (Ctrl+Shift+Z) | Undo / redo |
| Ctrl+Shift+O | Outline (heading list, click to jump) |
| F11 | Full screen |
| Ctrl+F, F3, Shift+F3 | Find, next, previous |
| Ctrl+Enter (in Replace box) | Replace all |
| Alt+Z | Toggle line wrap |
| Ctrl+= / Ctrl+- / Ctrl+0, Ctrl+wheel | Zoom in / out / reset (editor and preview; also in the status bar) |

### Formatting (in the editor; also on the format bar)

| Keys | Action |
|---|---|
| Ctrl+B / Ctrl+I / Ctrl+Shift+X / Ctrl+` | Bold / italic / strikethrough / inline code (toggle) |
| Ctrl+Alt+1…6, Ctrl+Alt+0 | Heading level, normal text |
| Ctrl+Shift+8 / 7 / 9 | Bulleted / numbered / task list (toggle) |
| Ctrl+Shift+. | Quote (toggle) |
| Ctrl+Enter | Toggle task done `[ ]` ⇄ `[x]` |
| Ctrl+K / Ctrl+Shift+K | Link / image |
| Ctrl+D | Insert today's date |
| Ctrl+Shift+D | Duplicate line(s) |
| Alt+↑ / Alt+↓ | Move line(s) up / down |
| Tab / Shift+Tab | Indent / outdent |

Format bar also has Code Block, Table and Rule. In HTML mode the same commands insert HTML tags.

### Editing helpers (Options menu)

- Auto-close brackets and quotes; typing `(`, `[`, `"`, `` ` ``, `*`, `_`, `~` with text selected wraps it
- Pasting a URL over selected text makes a link
- Enter continues lists, task lists and quotes
- Autosave (2 s after typing stops, for files that have been saved once), spell check, format bar, outline

## Editor bundle

`src/ui/editor.js` is a prebuilt CodeMirror bundle, so building Gloomywriter needs only Rust.
To change the editor itself, edit `ui-src/editor.js` and rebuild the bundle:

```sh
cd ui-src && npm install && npm run build   # writes src/ui/editor.js
```

## Layout

```
src/main.rs          window, WebView, commands, open/save/export, WebKitGTK tuning
src/textio.rs        encodings, line endings, atomic writes, outside-change detection
src/state.rs         recent files, last file, window geometry, crash recovery
src/native.rs        PDF export and clipboard images (GTK / WebKitGTK)
src/dialogs.rs       native file / message dialogs (GTK on Linux, rfd elsewhere)
src/ui/index.html    UI: toolbar, format bar, outline, find, sandboxed preview iframe
src/ui/editor.js     CodeMirror 6 bundle (generated from ui-src/editor.js)
ui-src/              source of the editor bundle (npm + esbuild)
src/ui/preview.css   preview / export stylesheet
packaging/           desktop entry, Arch PKGBUILD
```

The preview runs in a sandboxed iframe without access to the app's IPC bridge.

## Credits

- Editor: [CodeMirror 6](https://codemirror.net/) (MIT)
- Markdown: [pulldown-cmark](https://github.com/pulldown-cmark/pulldown-cmark) (MIT)
- WebView and window: [wry](https://github.com/tauri-apps/wry) (MIT / Apache-2.0),
  [tao](https://github.com/tauri-apps/tao) (Apache-2.0)
- Encoding: [encoding_rs](https://github.com/hsivonen/encoding_rs) ((MIT / Apache-2.0) and BSD-3-Clause),
  [chardetng](https://github.com/hsivonen/chardetng) (MIT / Apache-2.0)

See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for the bundled editor code.

Gloomywriter is not affiliated with the Rust Project or the Rust Foundation.

## License

[MIT](LICENSE) © 2026 gloomydog
