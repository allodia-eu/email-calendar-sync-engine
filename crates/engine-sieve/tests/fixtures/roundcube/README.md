# Scripts Roundcube's managesieve plugin wrote

The `*.sieve` files are the exact bytes Roundcube's managesieve plugin writes for the rule sets in
[`generate.php`](generate.php): the dialect the engine reads and writes
(`docs/design/filters-and-out-of-office.md`, decision 3). They are kept as observed, CRLF included
(`.gitattributes` marks them `-text`), so a test can say "the plugin wrote this", not "we think it
would".

## How they were made

On 2026-11-23, with `roundcube/roundcubemail:1.6.11-apache`
(`sha256:7191357d2ee2b50e4068571f683a85fec86f5b2f27b764e5850c5799f0ad89df`), PHP 8.4.15:

```sh
docker run --rm -i --entrypoint php roundcube/roundcubemail:1.6.11-apache < generate.php > out.txt
while read -r name written rewritten; do
  printf '%s' "$written" | base64 -d > "$name.sieve"
  [ "$written" = "$rewritten" ] || echo "$name: the plugin rewrites its own output differently"
done < out.txt
```

`generate.php` builds each rule set as the plugin's forms do (its rule array: tests, actions,
`join`, `disabled`, `name`), and prints the plugin's `as_text()` of it. It also reads that text
back with the plugin's own parser and prints `as_text()` again; for every file here the two were
identical, so these are scripts the plugin also reads as the rules it wrote.

The plugin is GPL. Nothing of it is in the engine: `generate.php` only calls it, and the engine's
reader and writer are written from the observed bytes. Values use reserved domains only.

## What the bytes show

- One `require ["a","b"];` first, names sorted, no spaces; omitted when nothing is required.
- Each rule: `# rule:[name]` on its own line (no line for an unnamed rule), then
  `if <test>`, a line with `{`, one action per line indented by a tab and ended with `;`, and a
  line with `}`. Every line ends in CRLF.
- Several tests: `allof (a, b)` or `anyof (a, b)`, a space before the parenthesis and `, `
  between tests. A rule for every message: `if true`.
- A disabled rule: `if false # <the tests as they would be written>`, the tests kept in the
  comment.
- String lists: `["a","b"]`. A value with a line end: a `text:` block, with periods doubled; the
  token after a block in a test starts on the next line.
- `address` writes its part before its match type (`address :domain :is`), and leaves `:all` out.

## The out-of-office reply: `reply_*.sieve`

The engine's reply reader and writer (`engine_sieve::dialect::reply`) are pinned to these.

**`reply_vacation_post.sieve` was saved by the plugin's settings page**, through its real
`rcube_sieve_vacation::vacation_post`, on 2026-11-23: the same image, with `managesieve` enabled,
`timezone` set to `Europe/Amsterdam`, `date_format` `Y-m-d`, and the Dovecot harness
(`docker/dovecot`, the rev1 service) as its IMAP and ManageSieve server. A script logged in as
`alice@test.local` and posted the vacation form (`vacation_status=on`, subject `Away`, two-line
reason, from `2030-01-02 10:00` to `2030-01-09 18:30`, interval `7` days, action `keep`); the
script the plugin stored, `roundcube`, was read back with `GETSCRIPT` and then deleted. It names
the rule in the page's language (`Out of Office`) and writes the user's zone: `:zone "+0100"`,
values ending in `+01:00`.

The other `reply_*` sets come from `generate.php`, built as the plugin's vacation engine builds
its rule (`rcube_sieve_vacation::set_vacation` and `vacation_post`, read in the same image):
`currentdate` tests on the `iso8601` part with the zone given, `allof` for two tests and `true` for
none, the rule named `Out-of-Office` as `set_vacation` names it, a disabled reply as any disabled
rule. `reply_zone` computes its zone and values with the plugin's own expressions from a
`DateTime` in `Europe/Amsterdam`, and reads as the same instants as the posted one.

- `reply_window`: both ends in UTC, `:days 7` and a subject, a two-line reason, then an ordinary
  rule;
- `reply_start`: a start alone, no subject;
- `reply_always`: no window (`if true`);
- `reply_disabled`: switched off, `if false # allof (…)`;
- `reply_date_zone`: the `date` part in a zone of `+0100`, the form the page writes with no time;
- `reply_zone`: the `iso8601` part in `+0100`;
- `reply_arguments`: every argument the plugin writes, in its order (`:seconds`, `:addresses`,
  `:subject`, `:handle`, `:from`), and `require ["vacation-seconds"]` alone, as it requires;
- `reply_received`: the window the plugin writes without the `date` extension, `anyof` of
  `header :regex "received"` tests from its own `build_regexp_tests` (called by reflection;
  `generate.php` loads Roundcube's bootstrap for it), which the engine reads as the reply with a
  window it cannot read as instants;
- `reply_redirect`: a reply that also redirects, the plugin's "incoming message" action, which the
  engine reads as a reply it cannot show and keeps when it writes over it;
- `reply_mime`: an HTML reply as the engine writes it, `:mime` and a reason that is a
  `multipart/alternative` of a text and an HTML part, beside `:days`, `:subject` and `:from`. The
  plugin writes no HTML reply of its own: neither its settings page (`vacation_post`, a plain
  textarea) nor its rule editor (`// @TODO: vacation :mime, :handle`) sets the flag. Its parser
  reads `:mime` as a flag and `as_text()` writes it last before the reason; its own rewrite of this
  set was identical, so a save of another rule in the plugin keeps the reply. Its settings page
  shows the reason as raw MIME, and saving the reply there builds the action anew without `:mime`.

The plugin takes as the reply the first rule whose first action is `vacation`, writes a new one
first, and writes the end of the window with `le`, holding through the second it names. Its own
`vacation_rule` set above has no `:zone`, so the date there is the server's local one: the engine
does not read that window.

## A disabled rule whose test spans lines: not one Roundcube keeps disabled

`if false # <test>` holds a test on one line. For a test with a value that spans lines (a
`text:` block), the engine considered writing `if allof (false, <test>)`. Run through the same
image, the plugin read this script

```sieve
# rule:[Fwd]
if allof (false, header :contains "subject" text:
two
lines
.
)
{
	redirect "x@example.com";
}
```

as a rule that runs: `disabled: false`, `join: true`, and the tests `not true` (its spelling of
`false`) and the header test. Written back unchanged, it kept `false`, so a save alone does not
re-arm it. But the plugin shows it as an enabled rule with an odd first test, and removing that
test there re-arms it, so a forwarding rule an import stored disabled could start forwarding from
an edit in Roundcube. The engine therefore never writes this form: the plan keeps no disabled rule
whose test spans lines (`RuleFeature::DisabledMultiLine`, which no Sieve vocabulary lists). The
reader still reads a hand-written one as disabled.
