<p align="center"><img src=".github/linux-pogue.svg" width="128" alt=""></p>

<h1 align="center">linux-pogue</h1>

<p align="center"><i>Linux games for Pogue.</i></p>

Runs the Linux games you already have for [Pogue](https://github.com/geoffwoollams/pogue): AppImages, programs, start scripts and
folders with a game in them. Nothing in the game is changed. linux-pogue puts a title bar above its window, in place of the
desktop's, and a menu over it, and ends when the game does.

It is one program for 64-bit Linux (glibc 2.35 or later), on x86-64. It has no games in it.

## Using it

```
linux-pogue launch "My Game.AppImage"
```

The menu (pause, screenshot, quit) opens with View+B on a controller or Shift+Esc. In full screen the title bar comes when the pointer is
at the top of the screen. The bar and the menu need X11, which Wayland desktops have as XWayland. A game that only speaks Wayland starts
all the same, without them.

The other commands and options are in
[Using it without Pogue](https://github.com/geoffwoollams/linux-pogue/wiki/Using-it-without-Pogue), and the settings in
[Settings](https://github.com/geoffwoollams/linux-pogue/wiki/Settings).

`log.txt` and unpacked AppImages live in `~/.local/share/pogue/runnerdata/linux-pogue/`. linux-pogue writes nothing beside a game, and its saves stay where the
game keeps them. When something goes wrong, see [Troubleshooting](https://github.com/geoffwoollams/linux-pogue/wiki/Troubleshooting).

## Licences

linux-pogue is under the GNU General Public License 3.0 or later ([LICENSE](LICENSE)). A release has the licences of everything in it in
`THIRD-PARTY`, and all the source beside it.

One term is added under section 7(b) of the GPL 3: the attribution **"Based on linux-pogue by Geoff Woollams,
https://github.com/geoffwoollams/linux-pogue"** must be kept in every copy, modified version and work based on it. [NOTICE](NOTICE)
says where.

The title bar and the menu are [pogue-overlay](https://github.com/geoffwoollams/pogue-overlay). It and the libraries used are in `upstream/`,
as their authors have them but without parts that aren't needed, each under its own licence.
