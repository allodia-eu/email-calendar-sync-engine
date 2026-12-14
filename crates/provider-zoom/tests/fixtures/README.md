# Zoom fixtures

The answers of the Zoom REST API that the offline tests replay, with every identifier replaced
by a reserved or made-up one: the address is `example.com`'s, the meeting ID, passcodes and
tokens are invented. A capture from a live run is scrubbed the same way before it is committed.

- `zoom-meeting-created.json`: `POST /v2/users/me/meetings` making a scheduled meeting, captured from a live run and scrubbed: the meeting ID, passcodes, host, links and chat channel are replaced; the dial-in numbers are Zoom's public ones as it answered them.
- `zoom-user-me.json`: `GET /v2/users/me`, captured from a live run and scrubbed the same way.
