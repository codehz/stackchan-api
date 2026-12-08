# Stack-chan NSH app

Mixed TSX + nshm client. Hop is `crates/stackchan-link` via `Session` in `ext/stackchan-native`. No WebRTC.

```
app/
  App.tsx                 connect / home smoke
  nsh.json
  ext/stackchan-native/   Session class
```

```sh
nsh check app
nsh test app
nsh run app --target linux
```

A second hop peer (`stackchan-host serve` or another nsh app) kicks this session.

See `docs/NSH-APP.md`.
