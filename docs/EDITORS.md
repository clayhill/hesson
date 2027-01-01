# Editors

`hsn lsp` is a language server. An editor that supports the Language Server Protocol starts
it and then shows:

- errors while you type, also in other files of the project
- the type of a variable, a method or a literal when you hover over it
- the definition of a method, variable, class or required file

It also formats a file, as `hsn fmt` does, when the editor asks for it. For an editor without
support for language servers there is `hsn fmt -`, which reads standard input and writes the
result to standard output.

A method that nothing calls has no types, because Hesson only checks what a program uses.
The hover text says so. After an error, the server shows the types from before the mistake.

In a project, files are checked as part of `src/main.hsn`. A spec, and a file that
`src/main.hsn` does not load, is checked by itself.

There is no VS Code extension yet, and no syntax colouring for any editor.

The tests talk to the server the way an editor does. The settings below follow the
documentation of the editors, and have not been tried yet.

## Neovim

For version 0.11 or later, in `init.lua`:

```lua
vim.filetype.add({ extension = { hsn = "hesson" } })
vim.lsp.config("hesson", {
  cmd = { "hsn", "lsp" },
  filetypes = { "hesson" },
  root_markers = { "Hesson.toml", ".git" },
})
vim.lsp.enable("hesson")
```

`K` shows the type, and `Ctrl-]` goes to the definition. `:lua vim.lsp.buf.format()` formats
the file.

## Helix

In `~/.config/helix/languages.toml`:

```toml
[language-server.hesson]
command = "hsn"
args = ["lsp"]

[[language]]
name = "hesson"
scope = "source.hesson"
file-types = ["hsn"]
roots = ["Hesson.toml"]
comment-token = "#"
indent = { tab-width = 2, unit = "  " }
language-servers = ["hesson"]
```

`Space k` shows the type, and `gd` goes to the definition. `:format` formats the file.
