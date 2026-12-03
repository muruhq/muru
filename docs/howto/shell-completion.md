# Tab completion in your shell

`muructl completion SHELL` prints the script that makes a shell complete
muructl's commands, subcommands and flags with the tab key, for `bash`,
`zsh` and `fish`. Load it when the shell starts, with one line in the
shell's own startup file:

| Shell | File | Line |
| --- | --- | --- |
| bash | `~/.bashrc` | `eval "$(muructl completion bash)"` |
| zsh | `~/.zshrc`, after `compinit` | `eval "$(muructl completion zsh)"` |
| fish | `~/.config/fish/config.fish` | `muructl completion fish \| source` |

A new shell then completes as you type:

```console
$ muructl rel<TAB>
$ muructl release sh<TAB>
$ muructl release show --js<TAB>
$ muructl release show --json
```

The script is made from the muructl that prints it, so it knows that
version's commands. Loading it at startup, as above, keeps the two
together when muructl is upgraded. A script saved to a file is the one
of the version that wrote it.

The values of arguments, such as the names of applications and
releases, are not completed. A file name is completed where a file is
expected.

## External commands

An [external command](external-commands.md), `muructl-NAME` run as
`muructl NAME`, is completed too:

- Its name is completed as a first word, beside muructl's own commands.
  The names are looked for as the tab key is pressed, so a command
  installed since the shell started is found.

- What follows the name is completed by the external command's own
  completion: whatever the shell has for `muructl-NAME`. With none, file
  names are completed.

`muructl completion --external` prints the names the scripts complete,
one a line.
