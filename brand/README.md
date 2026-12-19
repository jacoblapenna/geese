# The Geese brand

Geese looks like [FastATP](https://github.com/jacoblapenna/fastatp), because
it is built on it: the same Gander palette, the same one orange, and the name
in Space Grotesk Bold. The mark is Geese's own.

## The mark

Two geese in flight, reaching for each other with a wing the way the two
hands reach in the Sistine Chapel. The lower goose reaches up, and the upper
goose, in orange, arrives and reaches down. The long outer feathers are the
fingers, and they stop just short of touching.

| File | What it is | Use it |
| --- | --- | --- |
| `lockup-dark.svg`, `lockup-light.svg` | The mark beside the name | The title of a README or a page. The letters are outlines, so it looks the same with no font installed. |
| `mark-dark.svg`, `mark-light.svg` | The two geese | Wherever there is room, about 64 pixels tall or more. |
| `roundel-dark.svg`, `roundel-light.svg` | The mark in a circle | An avatar. |
| `favicon.svg` | One goose's head in the orange, the same on a light tab and a dark one | Browser tabs, and anywhere the mark would be smaller than 64 pixels. |

"Dark" and "light" name the page the file sits on. The upper goose is the
same orange on both, and only the lower goose changes with the text color.
Don't recolor the birds, turn the mark, or set it on a photo.

## Where the truth lives

`xtask/src/brand.rs` holds the drawing: the body's outline, how a wing is
built feather by feather, where the two geese sit, and the colors.
`brand/wordmark.json` holds `Geese` as outlines, drawn once from the font.

`cargo xtask brand --write` writes every SVG here from those two.
`cargo xtask brand` only reports what is out of date, and the tests fail
while anything is. Change the drawing in `brand.rs` and never in an SVG.

## The colors

| Color | Dark page | Light page | What it is for |
| --- | --- | --- | --- |
| The mark's orange | `#ff9a3d` | `#ff9a3d` | The upper goose and the favicon. Never text. |
| Text | `#eceef0` | `#15181b` | The lower goose and the name. |
| Raised surface | `#20242a` | `#eceef0` | The roundel's ground. |
| Border | `#333a42` | `#cdd2d8` | The roundel's ring. |

These are FastATP's tokens, and its `brand/README.md` holds the full palette
and the rules for using it.
