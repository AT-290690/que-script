# Seven-minute Que demo

This folder is a deliberately reliable live demo. It requires no network,
files, credentials, or editor setup once Que and the selected Wasm runtime are
installed.

Do a dry run with the exact commands below before presenting. Build the native
version before the event; do not compile it during the seven minutes.

```sh
que examples/demo/01-strict-warning.que --debug
que examples/demo/02-strict-fixed.que --debug
que explain examples/demo/03-grid-paths.que --opt
que examples/demo/03-grid-paths.que --opt

./scripts/compile-native-c.sh examples/demo/03-grid-paths.que examples/demo/build/native
examples/demo/build/native/main
```

The expected result of the fixed program is `19`. The route solver returns
`184756` in both Wasm and the prebuilt native executable.

## Run of show

| Time | Action | Point |
| --- | --- | --- |
| 0:00 | Open `03-grid-paths.que`. | “Que is a small Lisp for computation: portable Wasm first, with a native C path when a finished job needs it.” |
| 0:35 | Run `01-strict-warning.que --debug`. | The program produces `19`, but Que still reports that index zero was not proven safe. Correct output is not a proof. |
| 1:25 | Open and run `02-strict-fixed.que --debug`. | One explicit empty case removes the warning. The same check powers editor diagnostics. |
| 2:05 | Walk through `03-grid-paths.que`. | A compact dynamic-programming solver: reserve once, mutate locally, guard arithmetic deliberately. |
| 3:10 | Run `que explain examples/demo/03-grid-paths.que --opt`. | Show the inferred loop termination and safe bounds facts. `--opt` consumes these facts for lowering; `explain` makes them inspectable. |
| 4:20 | Run the Wasm command. | Same source compiles to portable Wasm and prints `184756`. |
| 4:50 | Run the prebuilt native executable. | The exact same Wasm program can go through wasm2c and a C compiler for a small, fast native executable. |
| 5:25 | Open the file in Neovim/VScode. | Show the language-server warning on file 01, then the clean file 02; optionally show types/completion. |
| 6:20 | Close honestly. | “It is intentionally computation-first today: types, static correctness feedback, predictable memory, portable Wasm, and a native escape hatch. Networking and persistence are next chapters.” |

## Stage checklist

- Use the locally built `que`, not a freshly installed binary.
- Have a terminal in this repository and a second terminal already sitting in
  `examples/demo`.
- Run all four commands once on the actual presentation machine.
- Keep `examples/demo/build/native/main` prebuilt and run it once before going
  on stage.
- Disable notifications and do not depend on Wi-Fi.
- If a command hiccups, show the open source and the already-built executable;
  the story still lands.
