# Third-Party Licenses and Attribution

Stainless REAPER MCP as a whole is released under the MIT License (`LICENSE`). Certain embedded components and ported algorithms carry their own upstream permissive license notices, which are preserved below and in the source files where they apply.

## Embedded Lua JSON codec (MIT)

The pure-Lua JSON codec in `bridge/stainless_reaper_mcp_bridge.lua` is adapted from an MIT-licensed implementation carrying the following notice, reproduced verbatim in the bridge header:

```
Copyright (c) 2026 David Russell
```

The full MIT permission notice and warranty disclaimer for this notice appear in `bridge/stainless_reaper_mcp_bridge.lua` and in `licenses/MIT-third-party.txt`.

## Algorithmic adaptations (Apache License 2.0)

Some state-builder helpers, parameter conversion patterns and style profile parameter data were adapted from Apache License 2.0 material, modified for this project's protocol and architecture. A copy of the Apache License, Version 2.0 is included in `licenses/Apache-2.0.txt`.
