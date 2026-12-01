# Scripts Stalwart wrote for its own reply

The exact bytes Stalwart stores for a JMAP `VacationResponse`, one file per window shape: none, a
start only, an end only, both. A host reading scripts over ManageSieve tells the server's own reply
script from a user's by these shapes (`dialect::scripts::plainly_server_reply`), and a reply held
off from one that runs (`dialect::scripts::holds_reply_off`). They are kept as observed, CRLF
included (`.gitattributes` marks them `-text`).

- `reply_*.sieve`: before 1.2, the script named `vacation`, with the reply switched on.
- `managed_*.sieve`: from 1.2, the script named `managed`, with the reply switched on;
  `managed_*_off.sieve` the same reply switched off, which Stalwart keeps under `if false`.
- `managed_rule.sieve`, `managed_rule_off.sieve`: the same script holding a server-side rule
  (`x:MailRule`) beside the reply, the reply on and off.

## How they were made

On the Stalwart harness (`docker/stalwart`), for each shape: `VacationResponse/set` with subject
`Away`, text body `I am away.`, and `fromDate`/`toDate` as the shape says
(`2030-01-02T09:00:00Z`, `2030-01-09T17:30:00Z`), then ManageSieve `GETSCRIPT`, the literal
written as received. The reply was switched off and the script deleted afterwards.

- `reply_*`: on 2026-11-24, `stalwartlabs/stalwart:v1.0.2`, `isEnabled: true`, `GETSCRIPT
  "vacation"`.
- `managed_*`: on 2026-12-01, `stalwartlabs/stalwart:v1.2.1`, `isEnabled: true` and then `false`,
  `GETSCRIPT "managed"`. For `managed_rule*`, with no window, after `x:MailRule/set` created a rule
  named `Read` that adds `$seen`.
