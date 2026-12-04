# Starting Peter Commander

[← Documentation](README.md)

The command-line arguments, and where the panes start.

```sh
peter-commander                    # current dir, or last session (see Settings)
peter-commander ~/projects         # left pane in ~/projects
peter-commander ~/projects ~/tmp   # left and right pane
peter-commander --edit [+N] [FILE] # just the editor, as pce
peter-commander --version          # also -v, -V, -version
peter-commander --help             # also -h
```

With the `pc` alias from the [install script](install.md#the-install-script),
`pc ~/projects` works the same.

## Where the panes start

- As usual, the left pane starts in the current directory, or where you
  left it with **Restore last session** (Options > Settings, see
  [Settings](settings.md)); the right pane starts where you left it.
- The first run starts both in the current directory.
- A directory given on the command line wins over where that pane would
  otherwise start, including the "Restore last session" setting.

## pce

`pce` is the built-in editor on its own (`pce FILE`, `pce +12 FILE`, or
`pce DIR` for the whole file manager there). See
[Editor: pce](editor.md#pce-the-editor-alone).

## A real terminal

Peter Commander is a TUI app and needs a real interactive terminal: it
won't run under a non-interactive script or with piped output.
