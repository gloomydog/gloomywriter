// Builds ../src/ui/editor.js (embedded into the Gloomywriter binary).
import { build } from 'esbuild';

await build({
  entryPoints: ['editor.js'],
  outfile: '../src/ui/editor.js',
  bundle: true,
  minify: true,
  format: 'iife',
  target: 'es2020',
  banner: {
    js: '/*! Gloomywriter editor bundle. Contains CodeMirror 6, Lezer, crelt, style-mod and w3c-keyname,\n' +
        ' * (C) Marijn Haverbeke and others, MIT License. See THIRD_PARTY_NOTICES.md. */',
  },
});
