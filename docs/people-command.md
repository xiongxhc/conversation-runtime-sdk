# The people command

The gateway binary has an owner-run mode for the people the runtime knows. It
never starts a session and reads nothing from standard input.

```text
conversation-runtime-gateway people list --config <path>
conversation-runtime-gateway people delete --config <path> --person <id>
```

The arguments must appear in exactly this order. `<path>` is the gateway's
configuration file and must be absolute, as for the gateway itself. `<id>` is a
decimal person identifier. The mode runs in the gateway's environment, with the
gateway's configuration file, and uses the memory database that file names. The
configuration needs a `[memory]` section. It can run while a gateway holds the
same database.

## Output

Each line on standard output is tab-separated.

`list` prints one line per person, in identifier order:

```text
<id>  <owner|person>  <provisional|mature>  conversation=<n>  file=<n>  <names>
```

`conversation` and `file` count the voice samples the person holds from each
source. `<names>` joins the person's names with `, `, or is `-` when there are
none.

`delete` prints one line:

```text
deleted  <id>  <names>
```

## Exit status and errors

The exit status is 0 on success and 1 otherwise. A failure prints one fixed
sentence on standard error, after `people command failed: `:

- `the owner cannot be deleted`
- `no person has that identifier`
- `the memory store refused the operation`
- `the report could not be written`, when standard output refuses the report. A
  `delete` that prints this has still deleted the person.
- the configuration error's own text, when the configuration is refused

Arguments that do not match a form print `people arguments are invalid`.
Standard error never carries a name, a path or a configured value.

## Deleting

`delete` removes the person's voice and every memory about them. It cannot be
undone. The owner cannot be deleted.
