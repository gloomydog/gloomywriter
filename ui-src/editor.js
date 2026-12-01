// CodeMirror 6 wrapper used by Gloomywriter's UI (src/ui/index.html).
// Build: `npm install && npm run build` -> ../src/ui/editor.js (embedded into the binary).

import { EditorState, EditorSelection, Compartment, StateField, Prec } from '@codemirror/state';
import { EditorView, keymap, Decoration, WidgetType, placeholder } from '@codemirror/view';
import { history, historyKeymap, defaultKeymap, indentWithTab, undo, redo } from '@codemirror/commands';
import { closeBrackets, closeBracketsKeymap } from '@codemirror/autocomplete';
import { syntaxHighlighting, HighlightStyle, indentUnit, bracketMatching } from '@codemirror/language';
import { tags as t } from '@lezer/highlight';
import { html } from '@codemirror/lang-html';
import { markdown } from '@codemirror/lang-markdown';

// ---------------------------------------------------------------- highlighting
// Colours come from CSS variables so light/dark themes need no reconfiguration.
const v = name => `var(--hl-${name})`;
const highlight = HighlightStyle.define([
  { tag: t.tagName, color: v('tag') },
  { tag: t.angleBracket, color: v('punc') },
  { tag: t.attributeName, color: v('attr') },
  { tag: t.attributeValue, color: v('str') },
  { tag: [t.comment, t.blockComment, t.lineComment], color: v('comment'), fontStyle: 'italic' },
  { tag: [t.documentMeta, t.meta, t.processingInstruction], color: v('meta') },
  { tag: [t.keyword, t.controlKeyword, t.moduleKeyword, t.operatorKeyword, t.definitionKeyword], color: v('kw') },
  { tag: [t.string, t.special(t.string), t.regexp], color: v('str') },
  { tag: [t.number, t.bool, t.null, t.atom, t.character, t.unit], color: v('num') },
  { tag: [t.propertyName, t.className, t.labelName], color: v('prop') },
  { tag: [t.function(t.variableName), t.function(t.propertyName)], color: v('fn') },
  { tag: t.heading, color: v('heading'), fontWeight: 'bold' },
  { tag: t.strong, fontWeight: 'bold' },
  { tag: t.emphasis, fontStyle: 'italic' },
  { tag: t.strikethrough, textDecoration: 'line-through' },
  { tag: [t.link, t.url], color: v('link') },
  { tag: t.monospace, color: v('code') },
  { tag: t.quote, color: v('quote'), fontStyle: 'italic' },
  { tag: t.contentSeparator, color: v('meta') },
  { tag: t.invalid, color: v('kw') },
]);

const baseTheme = EditorView.theme({
  '&': { height: '100%', backgroundColor: 'transparent' },
  '&.cm-focused': { outline: 'none' },
  '.cm-scroller': { fontFamily: 'inherit', lineHeight: '1.6', overflow: 'auto' },
  '.cm-content': { padding: '12px 0 50vh', caretColor: 'var(--fg)' },
  '.cm-line': { padding: '0 18px' },
  '.cm-cursor': { borderLeftColor: 'var(--fg)' },
  '.cm-placeholder': { color: 'var(--muted)' },
  '.cm-matchingBracket': { backgroundColor: 'var(--hl-match)', outline: 'none' },
  '.cm-blob': {
    padding: '0 4px', borderRadius: '4px', background: 'var(--hover)', color: 'var(--muted)',
    border: '1px solid var(--border)', fontSize: '0.9em', cursor: 'default',
  },
});

// ---------------------------------------------------------------- base64 folding
// Multi-MB `data:...;base64,...` runs never enter the editor: on load they are replaced by
// short tokens "⟦image/png;base64 · 3.7 MB #1⟧" (kept in a side table) and expanded again
// in getText(), which feeds saving and the preview. Keeping them out of the document keeps
// parsing, highlighting and layout fast. Tokens are drawn as atomic chips.
const BLOB = /data:[a-z0-9.+\/-]*(?:;[a-z0-9=.+-]+)*;base64,[A-Za-z0-9+\/=]{4096,}/gi;
const HAS_BLOB = /;base64,[A-Za-z0-9+\/=]{4096}/i;
const TOKEN = /\u27E6([^\u27E7\n]*?) #(\d+)\u27E7/g;
const fmtSize = n => (n >= 1048576 ? (n / 1048576).toFixed(1) + ' MB' : Math.max(1, Math.round(n / 1024)) + ' KB');

class BlobWidget extends WidgetType {
  constructor(label) { super(); this.label = label; }
  eq(o) { return o.label === this.label; }
  toDOM() {
    const s = document.createElement('span');
    s.className = 'cm-blob';
    s.textContent = this.label;
    s.title = 'Embedded base64 data (folded in the editor, kept in the file)';
    return s;
  }
  ignoreEvent() { return false; }
}

function scanTokens(text, offset, out) {
  if (!text.includes('\u27E6')) return;
  TOKEN.lastIndex = 0;
  let m;
  while ((m = TOKEN.exec(text))) {
    out.push(Decoration.replace({ widget: new BlobWidget('\u27E6' + m[1] + '\u27E7') })
      .range(offset + m.index, offset + m.index + m[0].length));
  }
}

const tokenField = StateField.define({
  create(state) {
    const out = [];
    scanTokens(state.doc.toString(), 0, out);
    return Decoration.set(out, true);
  },
  update(deco, tr) {
    if (!tr.docChanged) return deco;
    deco = deco.map(tr.changes);
    const doc = tr.state.doc;
    tr.changes.iterChangedRanges((fA, tA, fB, tB) => {
      const a = doc.lineAt(fB).from, b = doc.lineAt(tB).to;
      deco = deco.update({ filterFrom: a, filterTo: b, filter: () => false });
      const out = [];
      scanTokens(doc.sliceString(a, b), a, out);
      if (out.length) deco = deco.update({ add: out, sort: true });
    });
    return deco;
  },
  provide: f => [EditorView.decorations.from(f), EditorView.atomicRanges.of(view => view.state.field(f))],
});

// ---------------------------------------------------------------- editor factory
const BRACKETS = { closeBrackets: { brackets: ['(', '[', '{', '"', '`', '「', '『', '（'] } };

export function create(parent, opts = {}) {
  const cfg = { mode: 'markdown', wrap: true, pair: true, spell: false, placeholder: '' };
  let blobs = [];
  const fold = text => (HAS_BLOB.test(text) ? text.replace(BLOB, m => {
    const id = blobs.push(m);
    return '\u27E6' + m.slice(5, m.indexOf(',')) + ' \u00b7 ' + fmtSize(m.length * 3 / 4) + ' #' + id + '\u27E7';
  }) : text);
  const expand = text => (blobs.length && text.includes('\u27E6')
    ? text.replace(TOKEN, (t, label, n) => blobs[n - 1] || t) : text);
  // Pasting a data URI folds it; copying/cutting a token copies the real data.
  const clipboard = EditorView.domEventHandlers({
    paste(e, view) {
      const t = e.clipboardData && e.clipboardData.getData('text/plain');
      if (!t || !HAS_BLOB.test(t)) return false;
      e.preventDefault();
      view.dispatch(view.state.replaceSelection(fold(t)), { userEvent: 'input.paste', scrollIntoView: true });
      return true;
    },
    copy(e, view) { return copyOut(e, view, false); },
    cut(e, view) { return copyOut(e, view, true); },
  });
  function copyOut(e, view, cut) {
    const r = view.state.selection.main, t = view.state.sliceDoc(r.from, r.to);
    if (r.empty || !t.includes('\u27E6')) return false;
    e.preventDefault();
    e.clipboardData.setData('text/plain', expand(t));
    if (cut) view.dispatch({ changes: { from: r.from, to: r.to }, userEvent: 'delete.cut' });
    return true;
  }
  // WebKitGTK with inline preedit on (see main.rs): committing a composition (Enter) fires
  // deleteCompositionText + insertFromComposition. The delete cannot be cancelled and
  // removes the preedit; letting the browser re-insert it made CodeMirror read the DOM
  // change one position off ("これは" became "ここれは" and the following line break was
  // eaten). So the insert is cancelled and the committed text inserted here instead, where
  // the preedit was. (If a WebKit lets the delete be cancelled, the preedit is replaced.)
  // The DOM selection read back after the commit is shifted by one as well (Enter or
  // Backspace then replaced the wrong range), so the caret is put after the committed text.
  const ime = { start: -1, preedit: '', deleted: false, caret: -1 };
  const imeFix = !/Chrome|Android|Mac|iPhone|iPad/.test(navigator.userAgent) && /AppleWebKit/.test(navigator.userAgent)
    ? Prec.highest(EditorView.domEventHandlers({
      compositionstart(e, view) {
        Object.assign(ime, { start: view.state.selection.main.from, preedit: '', deleted: false, caret: -1 });
        return false;
      },
      compositionupdate(e) { ime.preedit = e.data || ''; return false; },
      beforeinput(e, view) {
        if (e.inputType === 'deleteCompositionText') {
          ime.deleted = true;
          if (!e.cancelable) return false;
          e.preventDefault();
          return true;
        }
        if (e.inputType === 'insertFromComposition') {
          e.preventDefault(); ime.deleted = false;
          commitPreedit(view, e.data || '');
          return true;
        }
        return false;
      },
      compositionend(e, view) {
        // Cancelled composition: the delete came but no insert.
        if (ime.deleted) { ime.deleted = false; commitPreedit(view, ''); }
        // CodeMirror may still pick up the shifted DOM selection after this event.
        const caret = ime.caret;
        if (caret >= 0) setTimeout(() => {
          const r = view.state.selection.main;
          if (ime.caret === caret && caret <= view.state.doc.length && !(r.empty && r.head === caret))
            view.dispatch({ selection: EditorSelection.cursor(caret) });
          ime.caret = -1;
        }, 0);
        return false;
      },
    }))
    : [];
  function commitPreedit(view, text) {
    // Take in the DOM change of an uncancellable delete first. (`observer` is internal to
    // CodeMirror; its own key handling flushes the same way.)
    try { view.observer.flush(); } catch (_) { /* older/newer CodeMirror: the check below copes */ }
    const p = ime.preedit, doc = view.state.doc, s = ime.start;
    ime.preedit = '';
    let from, to;
    if (s >= 0 && p && s + p.length <= doc.length && doc.sliceString(s, s + p.length) === p) {
      from = s; to = s + p.length;          // the preedit is still in the document: replace it
    } else if (s >= 0 && s <= doc.length) {
      from = to = s;                        // the delete went through: insert where it was
    } else {
      ({ from, to } = view.state.selection.main);
    }
    if (!text && from === to) { ime.caret = -1; return; }
    ime.caret = from + text.length;
    const same = doc.sliceString(from, to) === text;
    view.dispatch({
      changes: same ? [] : { from, to, insert: text },
      selection: EditorSelection.cursor(ime.caret),
      userEvent: same ? 'select' : 'input.type.compose',
      scrollIntoView: true,
    });
  }

  const lang = new Compartment(), wrap = new Compartment(), pair = new Compartment();
  const spell = new Compartment(), ph = new Compartment();

  const langExt = () => (cfg.mode === 'html' ? html() : markdown());
  // Markdown only: typing * _ ~ with a selection wraps it.
  // (text is '' when an input method deletes, e.g. Backspace inside a Japanese preedit,
  // and ''.includes would match: check the length, or deletions would be undone.)
  const wrapChars = EditorView.inputHandler.of((view, from, to, text) => {
    if (!cfg.pair || cfg.mode !== 'markdown' || from === to || text.length !== 1 || !'*_~'.includes(text)) return false;
    const sel = view.state.sliceDoc(from, to);
    view.dispatch({
      changes: { from, to, insert: text + sel + text },
      selection: EditorSelection.single(from + 1, from + 1 + sel.length),
      userEvent: 'input.type',
    });
    return true;
  });

  const listener = EditorView.updateListener.of(u => {
    if (u.docChanged && opts.onChange) opts.onChange(u);
    if ((u.selectionSet || u.docChanged) && opts.onSelection) opts.onSelection(u);
  });

  const makeState = doc => EditorState.create({
    doc,
    extensions: [
      history(),
      Prec.high(keymap.of(closeBracketsKeymap)),
      keymap.of([...defaultKeymap, ...historyKeymap, indentWithTab]),
      indentUnit.of('    '),
      EditorState.tabSize.of(4),
      EditorState.languageData.of(() => [BRACKETS]),
      bracketMatching(),
      syntaxHighlighting(highlight),
      baseTheme,
      tokenField,
      imeFix,
      clipboard,
      wrapChars,
      listener,
      lang.of(langExt()),
      wrap.of(cfg.wrap ? EditorView.lineWrapping : []),
      pair.of(cfg.pair ? closeBrackets() : []),
      spell.of(EditorView.contentAttributes.of({ spellcheck: cfg.spell ? 'true' : 'false', autocapitalize: 'off', autocorrect: 'off' })),
      ph.of(cfg.placeholder ? placeholder(cfg.placeholder) : []),
    ],
  });

  const view = new EditorView({ state: makeState(''), parent });
  const reconf = (c, ext) => view.dispatch({ effects: c.reconfigure(ext) });
  const doc = () => view.state.doc;

  return {
    view,
    scrollDOM: view.scrollDOM,
    /** Full document with embedded data expanded (for saving / preview). */
    getText: () => expand(doc().toString()),
    /** Embedded data behind token "#n" (1-based), or undefined. */
    blob: n => blobs[n - 1],
    /** The CodeMirror Text (iterate it instead of building one big string). */
    doc,
    /** Editor text as shown (tokens instead of embedded data); positions refer to this. */
    text: () => doc().toString(),
    length: () => doc().length,
    slice: (a, b) => doc().sliceString(a, b),
    /** Replace the whole document; resets undo history. */
    setText(text) { blobs = []; view.setState(makeState(fold(text))); },
    sel() { const r = view.state.selection.main; return [r.from, r.to]; },
    setSel(a, b = a, scroll = true) {
      view.dispatch({ selection: EditorSelection.single(a, b), scrollIntoView: scroll });
    },
    /** One undoable edit; selection defaults to the end of the inserted text. */
    replace(a, b, text, selA, selB) {
      const end = a + text.length;
      view.dispatch({
        changes: { from: a, to: b, insert: text },
        selection: EditorSelection.single(selA ?? end, selB ?? selA ?? end),
        scrollIntoView: true,
        userEvent: 'input',
      });
    },
    /** Several replacements as one undoable step (e.g. Replace All). */
    replaceMany(changes) { view.dispatch({ changes, userEvent: 'input' }); },
    lineStart: pos => doc().lineAt(pos).from,
    lineEnd: pos => doc().lineAt(pos).to,
    lineCol() {
      const p = view.state.selection.main.head, l = doc().lineAt(p);
      return [l.number, p - l.from + 1];
    },
    scrollToPos(pos, margin = 12) {
      view.dispatch({ effects: EditorView.scrollIntoView(pos, { y: 'start', yMargin: margin }) });
    },
    /** Document position of the first line visible at the top of the editor. */
    topPos() {
      return view.lineBlockAtHeight(Math.max(0, view.scrollDOM.scrollTop - view.documentPadding.top)).from;
    },
    focus: () => view.focus(),
    hasFocus: () => view.hasFocus,
    undo: () => undo(view),
    redo: () => redo(view),
    setMode(m) { cfg.mode = m; reconf(lang, langExt()); },
    setWrap(on) { cfg.wrap = on; reconf(wrap, on ? EditorView.lineWrapping : []); },
    setPair(on) { cfg.pair = on; reconf(pair, on ? closeBrackets() : []); },
    setSpell(on) {
      cfg.spell = on;
      reconf(spell, EditorView.contentAttributes.of({ spellcheck: on ? 'true' : 'false', autocapitalize: 'off', autocorrect: 'off' }));
    },
    setPlaceholder(text) { cfg.placeholder = text; reconf(ph, text ? placeholder(text) : []); },
    setFontSize(px) { view.dom.style.fontSize = px + 'px'; view.requestMeasure(); },
  };
}

window.MDEditor = { create };
