# Usta brand

*Usta* means master craftsman. The look is a master's workshop: a steel bench, bone-white chalk, one tool-yellow.
No gradients, no glow, no emoji. Colour is only used to say something.

## Mark

The original isometric U: two folded panes standing on a diamond base (the team's panes joined on one bench),
redrawn clean and symmetric on 2026-12-18. Gemini made the cleaned-up picture from the old logo; `build.py` holds
its corners as a vector, so it is sharp at any size. Colours: cyan left, violet base, pink right (`ORIGINAL`); a
chalk-and-yellow version in the workshop colours is `logo-mark-workshop.svg` (`WORKSHOP`).

Every file here is made by `python3 brand/build.py` (needs `rsvg-convert` and `iconutil`). Change the numbers
there, never the files. The app draws the same mark in code (`UstaLogo.swift`).

| File | Use |
| --- | --- |
| `logo-mark.svg`, `logo-mono.svg` | the mark alone, in colour and in one colour |
| `logo-lockup.svg`, `png/logo-lockup-720.png` | mark and wordmark, README header |
| `logo.svg`, `png/icon-*.png`, `Usta.iconset`, `Usta.icns` | the app icon |
| `og-card.*`, `repo-cover.*` | link preview and GitHub social picture |

## Colour

| Token | Hex | Use |
| --- | --- | --- |
| Coal | `#111110` | background |
| Bench | `#181817`, `#1F1F1D`, `#2A2A27` | panels, cells, raised things |
| Edge | `#30302C`, `#4A4A44` | borders |
| Chalk | `#EDEBE4` | text, the mark |
| Dim | `#A3A198`, `#72716A` | secondary text |
| Signal | `#FFC400` | the one brand colour: the main button, the selected thing. Text on it is `#161200`, never white |
| OK / Info / Caution / Warn / Danger | `#4FB477` `#7AA7D9` `#D9A441` `#F0883E` `#E5534B` | status, one meaning each |

Roles get muted paint-chip colours and a line icon (`UstaTheme.roleColor`, `roleSymbol`), never an emoji.

## Type

System fonts only. Headings: SF Pro Expanded, heavy, like lettering stamped on a tool. Small labels: SF Mono,
capitals, tracked. Body: SF Pro.

## Shape

Tight corners (3–8 px). Chips are tags, not pills. Flat fills, 1 px borders, no shadows or blur.

## Still in the old look

`screenshots/`, `usta-v0.2-features.gif`, the website's hero video and the LinkedIn pictures show the app before
this brand. They need new captures of the app.
