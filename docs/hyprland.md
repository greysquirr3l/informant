# Hyprland window rules

Informant's windows are native Wayland clients whose `app_id` is also their
Hyprland class. The classes are:

| Window | app_id / class | Size |
| --- | --- | --- |
| Prompt | `io.github.greysquirr3l.informant.prompt` | 440 x 380 |
| Monitor | `io.github.greysquirr3l.informant.monitor` | 1100 x 900 |
| Control Center | `io.github.greysquirr3l.informant.control-center` | 360 x 600 |

The prompt window opens on demand from a notification's "Details..." action and
must float, stay at its compact size and open centred. The monitor uses the same
treatment at its larger size. The Control Center opens on demand from the tray
(SNI Activate or the menu entry) or `informant control-center`; it floats at its
compact size and closes on focus loss or Escape. The `hyprland.conf` block below
centres it; the Lua block anchors it to the cursor instead.

## hyprland.conf

Current Hyprland syntax (0.51 and later):

```conf
# Connection prompt: 440x380, floating, centred.
windowrule = float on, class:^(io\.github\.greysquirr3l\.informant\.prompt)$
windowrule = size 440 380, class:^(io\.github\.greysquirr3l\.informant\.prompt)$
windowrule = center on, class:^(io\.github\.greysquirr3l\.informant\.prompt)$

# Monitor: 1100x900, floating, centred.
windowrule = float on, class:^(io\.github\.greysquirr3l\.informant\.monitor)$
windowrule = size 1100 900, class:^(io\.github\.greysquirr3l\.informant\.monitor)$
windowrule = center on, class:^(io\.github\.greysquirr3l\.informant\.monitor)$

# Control Center: 360x600, floating, centred.
# Cursor-anchored placement uses the expression move rule in the Lua section.
windowrule = float on, class:^(io\.github\.greysquirr3l\.informant\.control-center)$
windowrule = size 360 600, class:^(io\.github\.greysquirr3l\.informant\.control-center)$
windowrule = center on, class:^(io\.github\.greysquirr3l\.informant\.control-center)$
```

Older Hyprland syntax (before 0.51) drops the ` on` suffix:

```conf
windowrule = float, class:^(io\.github\.greysquirr3l\.informant\.prompt)$
windowrule = size 440 380, class:^(io\.github\.greysquirr3l\.informant\.prompt)$
windowrule = center, class:^(io\.github\.greysquirr3l\.informant\.prompt)$

windowrule = float, class:^(io\.github\.greysquirr3l\.informant\.monitor)$
windowrule = size 1100 900, class:^(io\.github\.greysquirr3l\.informant\.monitor)$
windowrule = center, class:^(io\.github\.greysquirr3l\.informant\.monitor)$

windowrule = float, class:^(io\.github\.greysquirr3l\.informant\.control-center)$
windowrule = size 360 600, class:^(io\.github\.greysquirr3l\.informant\.control-center)$
windowrule = center, class:^(io\.github\.greysquirr3l\.informant\.control-center)$
```

## Lua configuration (Hyprland 0.57+)

```lua
hl.window_rule({
    match = { class = "^(io\\.github\\.greysquirr3l\\.informant\\.prompt)$" },
    float = true,
    size = { 440, 380 },
    center = true,
})

hl.window_rule({
    match = { class = "^(io\\.github\\.greysquirr3l\\.informant\\.monitor)$" },
    float = true,
    size = { 1100, 900 },
    center = true,
})

-- Control Center: 360x600, floating, positioned at the cursor and clamped
-- inside the monitor so the popover never leaves the screen edges.
hl.window_rule({
    match = { class = "^(io\\.github\\.greysquirr3l\\.informant\\.control-center)$" },
    float = true,
    size = { 360, 600 },
    move = {
        "max(20, min(cursor_x - (window_w*0.50), monitor_w - window_w + 20))",
        "max(20, min(cursor_y - 50, monitor_h - window_h + 20))"
    },
})
```

The class has dots escaped because Hyprland matches it as a regular expression.
Confirm the live class after opening a window with `hyprctl clients -j`; the
`class` field must equal the `app_id` above.
