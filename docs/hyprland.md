# Hyprland window rules

Informant's windows are native Wayland clients whose `app_id` is also their
Hyprland class. The classes are:

| Window | app_id / class | Size |
| --- | --- | --- |
| Prompt | `io.github.greysquirr3l.informant.prompt` | 440 x 300 |
| Monitor | `io.github.greysquirr3l.informant.monitor` | 1100 x 900 |

The prompt window opens on demand from a notification's "Details..." action and
must float, stay at its compact size and open centred. The monitor uses the same
treatment at its larger size.

## hyprland.conf

Current Hyprland syntax (0.51 and later):

```conf
# Connection prompt: 440x300, floating, centred.
windowrule = float on, class:^(io\.github\.greysquirr3l\.informant\.prompt)$
windowrule = size 440 300, class:^(io\.github\.greysquirr3l\.informant\.prompt)$
windowrule = center on, class:^(io\.github\.greysquirr3l\.informant\.prompt)$

# Monitor: 1100x900, floating, centred.
windowrule = float on, class:^(io\.github\.greysquirr3l\.informant\.monitor)$
windowrule = size 1100 900, class:^(io\.github\.greysquirr3l\.informant\.monitor)$
windowrule = center on, class:^(io\.github\.greysquirr3l\.informant\.monitor)$
```

Older Hyprland syntax (before 0.51) drops the ` on` suffix:

```conf
windowrule = float, class:^(io\.github\.greysquirr3l\.informant\.prompt)$
windowrule = size 440 300, class:^(io\.github\.greysquirr3l\.informant\.prompt)$
windowrule = center, class:^(io\.github\.greysquirr3l\.informant\.prompt)$
```

## Lua configuration (Hyprland 0.57+)

```lua
hl.window_rule({
    match = { class = "^(io\\.github\\.greysquirr3l\\.informant\\.prompt)$" },
    float = true,
    size = { 440, 300 },
    center = true,
})

hl.window_rule({
    match = { class = "^(io\\.github\\.greysquirr3l\\.informant\\.monitor)$" },
    float = true,
    size = { 1100, 900 },
    center = true,
})
```

The class has dots escaped because Hyprland matches it as a regular expression.
Confirm the live class after opening a window with `hyprctl clients -j`; the
`class` field must equal the `app_id` above.
