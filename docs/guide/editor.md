# Editor support

A nami file is plain text, indented with tabs. Settings on namiOS has the only editor with support for the nami language.

## Check a file

`nami check` reports errors by line. `nami apply` runs it first.

```sh
nami check system.nami
```

It validates keys, value types, package names against the catalog, and secrets.
