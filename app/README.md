# Stack-chan NSH app

Mixed TSX + nshm client. Hop is `crates/stackchan-link` via `Session` in `ext/stackchan-native`. No WebRTC.

```
app/
  App.tsx                 state, handlers, layout composition
  chrome/                 header, settings, tabs, toasts
  panels/                 pose, light, info panels
  preview/                live/still stage and actions
  ui/                     shared buttons, sliders, stats, swatches
  constants.ts            tunables and shared types
  format.ts               display helpers
  session.ts              hop session singleton
  still.ts                still file name
  nsh.json
  ext/stackchan-native/   Session class
```

Tests are split by concern: `session.test.ts`, `still.test.ts`, `layout.test.tsx`,
`panels.test.tsx`, `preview.test.tsx`.

```sh
nsh check app
nsh test app
nsh run app --target linux
```

A second hop peer (`stackchan-host serve` or another nsh app) kicks this session.

See `docs/NSH-APP.md`.
