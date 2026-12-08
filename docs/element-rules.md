# Element rules

A `.theme.css` can style Discord's elements as well as set its color tokens. Rules whose selectors name elements sit in the same file as the `:root` tokens:

```css
:root { --background-base-low: #16181d; --panel: #16181d; --line: #53607933; }

#sidebar-nav, #user-panels { background: var(--panel); border: 1px solid var(--line); border-radius: 16px; }
#sidebar-nav:hover { border-color: #46aec5; }
#user-panels > div:nth-child(1) { display: none; }
```

The token reader takes `:root`, `.theme-dark`, `.theme-light` and `@media (prefers-color-scheme)` as before; everything else is an element rule. Element rules inside those blocks apply in their mode as the tokens do (`.theme-light { #sidebar-nav { background: #f2f3f5; } }`), and `var()` reads that mode's variables, with CSS's fallback. Quick CSS is read after the theme as if it were the theme's last lines: its variables reach the theme's rules, the theme's reach its own, and its rules come last. `@shader background` is left to shader-background. A variable whose name is no Mana token (`--panel`) is the theme's own; a palette alias such as `--bg-4` expands into tokens, so a theme keeps its own names apart from those.

Phoenix has no DOM. While Discord lays out an element, its window holds the stack of element IDs from the root down to it; that stack, with a level for each container without an ID, is the element's path, and selectors match it as CSS matches a DOM path. IDs (`#dm-list`) are strings Discord's engineers wrote and work like classes; component type names (`Avatar`) work like tag names. A rule is written into the element's style each frame, before Discord lays it out. Rules apply in file order and a later one wins; there is no specificity.

Property and at-rule names are read in any case, IDs, type names and font families as written. A theme has up to 4096 rules, one for each selector, and a selector up to 1024 bytes.

A mistake costs what it costs in CSS: the declaration, rule or at-rule is left out and the rest loads. What is over a limit is left out the same way. Each is logged as `element rules: <file>: line <n>: <why>`. A test in `crates/themes/src/elements/mod.rs` holds the tables below to the reader.

## Selectors

| Selector | Read | |
|---|---|---|
| `#dm-list #dm` | yes | an ID anywhere under another |
| `#app-body > #sidebar-nav` | yes | directly under: a container or component between them is a level |
| `#a, #b` | yes | |
| `#chat-row-*`, `#list > * > #row` | yes | `*` in a name is any run of characters, and alone any name; `div` is any container |
| `Avatar > div`, `mana_gpui::components::avatar::Avatar > div` | yes | a type name by its last part or whole, never the last part |
| `div`, `div[id]`, `div:not([id])` | yes | any container, one with an ID, one without |
| `#x:nth-child(2)`, `#x:first-child`, `#x:nth-last-child(2)`, `#x:nth-child(odd)` | yes | every child counts; each row of a scrolling list is a first child |
| `#x:not(:first-child)` | yes | one part inside |
| `#x:hover` | yes | at the very end, on a container with an ID |
| `#x svg`, `#x > node` | yes | an icon, a layout box that is no container |
| `#x::text`, `#x::icon`, `#x::image`, `#x::box`, `#x::after`, `#x::before` | yes | what `#x` paints, and rectangles added to it |
| `*`, `body`, `#app-mount` | no | the token reader's, like `:root`: they hold variables and rules, and a property in them does nothing |
| `Avatar` | no | a type name is never what a rule styles |
| `dm-list` | no | an ID is written `#dm-list` |
| `.dm` | no | there are no classes |
| `div#x` | no | an ID stands alone |
| `#a + #b`, `#a ~ #b` | no | a path holds ancestors, not siblings |
| `#a img` | no | the images an element paints are `#a::image` |
| `#a:focus`, `#a:active` | no | `:hover` is the one state |
| `#x > div:hover`, `#x svg:hover` | no | `:hover` goes on a container with an ID |
| `#a:nth-child(2n+1)` | no | a position is a number, `odd` or `even` |
| `#a:not(#b, #c)` | no | `:not(#b):not(#c)` |
| `div:nth-child(2)::text` | no | what is painted is found by names alone |

## Properties

| Declaration | Read | |
|---|---|---|
| `background: #16181d`, `background: rgb(22 24 29 / 50%)` | yes | any color the token reader reads |
| `background-tint: #ffffff20` | yes | the color of a solid background Discord set itself, its alpha times the tint's, whatever rules set before: the hover and selection fills Discord's components draw keep their states and fades. On a container or `::box` |
| `color: #fff` | yes | on a container, also the text painted inside it, unless its `:hover` sets a color; on `svg`, the icon |
| `border: 2px solid #333`, `border: 1px solid rgb(83, 96, 121)` | yes | solid only |
| `border-color: #333`, `border-top-width: 0`, `border-width: 1px 0` | yes | |
| `border-radius: 16px`, `border-top-left-radius: 0` | yes | |
| `padding: 4px 8px`, `margin-right: 12px`, `inset: 0`, `top: 100%` | yes | one to four values; a percentage is of the parent |
| `padding-inline: 4px 8px`, `margin-block: 2px`, `inset-inline: 0`, `border-block-width: 1px` | yes | two opposite sides, start then end |
| `padding-inline-start: 4px`, `inset-block-end: 0`, `border-inline-end-width: 1px` | yes | one side, as for left-to-right text |
| `width: 49px`, `height: 50%`, `min-width: 0`, `max-height: 10px`, `gap: 12px` | yes | |
| `measure-width: sidebar` | yes | remembers the element's width as Discord set it |
| `measure-width: sidebar; width: sidebar+84` | yes | a remembered width, plus or minus a number; the rule that measures it may come later or sit in the theme while this one is in Quick CSS |
| `width: fit` | no | no `measure-width` names it |
| `position: absolute` | yes | `absolute` or `relative` |
| `display: none` | yes | |
| `display: flex` | no | an element is flex or block as Discord made it |
| `flex-direction: column`, `align-items: center`, `align-self: flex-end`, `justify-content: space-between` | yes | on a container, with CSS's keywords |
| `align-items: middle` | no | |
| `opacity: 0.5` | yes | |
| `opacity: 50%` | no | a number from 0 to 1 |
| `overflow: visible` | yes | `visible`, `clip` or `hidden` |
| `content: "chat"` | yes | on `::before` and `::after`, one line of up to 200 bytes |
| `font-family: "DM Mono"`, `font-size: 16px`, `font-weight: 500`, `line-height: 16px` | yes | on `::before` and `::after`, their text; on a container they reach none of Discord's text, which brings its own font, so change a family everywhere with `@font-face` |
| `line-height: 1.5` | no | write px |
| `color: #fff !important` | no | a later rule wins |
| `width: calc(100%)` | no | |
| `width: 12` | no | a length has a unit; `0` alone does not need one |
| `border-width: 1dpx` | yes | a pixel not multiplied by Discord's zoom, for hairlines |
| `colour: #fff` | no | unknown property |

Lengths are pixels at 100% zoom: Discord multiplies its own sizes by its zoom, and the rules' lengths in `px` are multiplied the same way; `dpx` are not.

## At-rules

| CSS | Read | |
|---|---|---|
| `@font-face { font-family: "Figtree"; src: url("fonts/Figtree.ttf"); }` | yes | a font file in the themes folder, for Discord's process only (macOS; on Linux the face is left out with a warning); the name is a family the file holds, or the face is left out with a warning naming what it holds; a file over 64 MiB is left out too |
| `@font-face { font-family: "gg sans"; src: url("fonts/Figtree.ttf"); }` | yes | one of Discord's families named for a file of one family stands for it |
| `@font-face { font-family: "X"; src: local("Y"); font-weight: 700; }` | no | that descriptor is left out and the face kept: the font's own weights and styles are used |
| `@font-face { font-family: "gg sans"; src: local("Figtree"); }` | yes | Discord's main or code family (`gg sans`, `ABC Ginto…`, `gg sans mono`) stands for another; a plugin's fonts win; left out when the family is one the theme brings in files, none registered, and is not installed |
| `@import "palette.css";` | no | a theme is one file: `@import` is not read |
| `.theme-light { #x { gap: 4px; } }`, `@media (prefers-color-scheme: dark) { #x { gap: 4px; } }` | yes | in that mode only |
| `@media (min-width: 800px) { #x { gap: 4px; } }` | no | `@media` is read for `prefers-color-scheme` only |
| `@layer base { }` | no | |

## Where rules are applied

| Rule ends in | Applied | Hook |
|---|---|---|
| a container (`#id`, `div`) | as the container is laid out, into its style or its hover style; `background-tint` only where Discord set a solid background | `Div`'s layout and its children's |
| `svg` | as an `Svg` is laid out, into its style; with no position in the selector, also its color as any icon is painted | `Svg`'s layout |
| `node` | into the style the box hands the layout engine | the layout request |
| `::text`, `::icon`, `::image`, `::box` | as GPUI paints it, on a copy of the color, corners or quad; so `::text` takes a color, not a font | `Window::paint_glyph`, `paint_svg`, `paint_image`, `paint_quad` |
| `::before`, `::after` | painted with the element's background, or over its border when it has text | `paint_quad`, `paint_glyph` |
| `@font-face` | when the theme is applied | the font lookup |

Every hook goes in as Discord starts and stays in; while no rule in effect needs it, it passes every call straight on. If a locator misses, a hook does not go in or one panics, element rules are off for the rest of the run: the hooks pass every call on, the log and a banner say why, and the theme's tokens apply as before. If only the locator for text misses, only `content` is off, with its rectangle, and the log says why. Element rules run on macOS on Apple silicon and Linux on x86-64 only. Windows is not supported, nor is macOS on Intel: there, as anywhere else, they stay off with a warning. An `svg` rule with a position in its selector reaches only GPUI's `Svg`, not Mana's own icon element or a Lottie icon.
