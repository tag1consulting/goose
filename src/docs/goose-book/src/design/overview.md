# Design Investigations

Goose is before 1.0, which leaves room to investigate a design before
building it: survey how other tools solve the same problem, draft a design,
review it, prototype it behind an off by default Cargo feature, and measure
it before deciding whether it belongs in a release.

This section collects that work. Each page states its decision first: build
it, build a smaller version of it, defer it, or do not build it. The
evidence follows.

- [Request Hooks](request-hooks.md): whether Goose should get a request
  hook (middleware) layer for signing requests, adding trace headers,
  response checks, carrying a token into the next request, recording
  traffic and injecting faults.
