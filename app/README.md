# Stack-chan NSH app

Mixed TSX + nshm client. Hop is `crates/stackchan-link`; this crate does not speak UDP yet.

```
app/
  App.tsx
  nsh.json
  ext/stackchan-native/   nshm hello (component / module / class)
```

```sh
nsh check app
nsh test app
nsh run app --target linux
```

See `docs/NSH-APP.md`.
