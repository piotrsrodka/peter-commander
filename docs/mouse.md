# Mouse

[← Documentation](README.md)

What clicks, double clicks, the wheel and drags do.

The mouse works with Settings: **App mouse clicks** (on by default).
**Terminal mouse** leaves it to the terminal, to select text.

| Mouse | Does |
|---|---|
| Click | On a row: the cursor goes there, and that pane (or the quick view, or the editor) gets the keyboard |
| Double click | Opens the row as Enter does; a text file (a script too) opens in the editor, as F4 |
| Right click | Marks the row, as Insert; the cursor stays put |
| Wheel | Scrolls the list or view under it; the cursor and the keyboard stay where they are |
| Column header | Sorts by that column, again the other way |
| Path in a title | Copies the path (said on the menu bar, by the titles) |
| Border between the panes | Drag to resize them (20 columns each at least), kept for the next start; a double click on it (or Options > Equal Panes) puts it back at 50/50, kept as well |

- The menu bar, its items and the F-key bar take clicks, and so do dialogs'
  buttons and fields, the Settings switches and the help box's footer.
- In the editor a click places the cursor, Shift+click or a drag selects.
- In the quick view's text a drag selects, a double click selects a word,
  Shift+click stretches the selection and a plain click lets go of it
  (see [Selecting and copying text](quick-view.md#selecting-and-copying-text)).
- In [Two Columns](panes.md#two-columns) clicks go by the column they're
  in, and the wheel scrolls a column a notch.
- A click on the command line moves its cursor; one on the quick view gives
  it the keyboard.
- Tree view: a click on `▸`/`▾` opens or closes the directory.
- The pointer turns to a hand over what takes a click, or a resize arrow
  over the border, in terminals that support OSC 22.
