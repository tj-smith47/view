# Unsaved text after a crash

Open the file again. Text you had not saved comes back with it, and a notice
names the file. Save it to keep the text.

This needs swap files on, which is Neovim's default. `:set swapfile?` prints
`swapfile` when they are.

## Where unsaved text is kept

Unsaved text is in a swap file, in the folder `:echo &directory` prints. The
name is the full path of your file with each `/` written as `%`, and it ends in
`.swp`, `.swo`, `.swn` and so on:

```
~/.local/state/nvim/swap/%home%ana%notes.txt.swp
```

The swap file stays until you save the text it gave you. The save removes it.
If you leave without saving, the next open brings the text back again. A write
made under `:noautocmd` leaves the swap file where it is. So does a save after
a plugin runs `:doautocmd BufReadPost` in the buffer, and the next open can
bring the old text back.

## Older copies

A file has one swap file for each crash before a save. The newest text opens,
and a notice says when another copy is left. To read the others:

1. Save your file.
2. Run `:recover` in its window. With several swap files it asks for a number.
3. Copy what you need, then run `:edit!` to return to the saved file.
4. Delete the swap files you are done with.

If you run `:noautocmd recover!` before you save, the next save deletes the
newest text.

`:recover` looks in every folder `:echo &directory` prints. A notice counts the
copies in the first folder that has one.

## When the file opens as it is on disk

- **The name has a `$`.** A notice says when there is a swap file. Run
  `:recover` with the path of the swap file, and press `<Tab>` after the folder
  to complete it. The window can show another file name afterwards, so write
  the text to a new file: `:write recovered.txt`.
- **The file is open in another editor.** Its unsaved text is still in that
  editor.
- **The name has a space or a comma before a `~`**, and there are several swap
  files or `'directory'` names several folders. Run `:recover` with the path of
  the swap file. After a save, delete the swap file yourself.

## Swap files from another machine

A swap file from another machine opens when it is the only one, and a save
keeps it. The editor that wrote it may still be running there. An editor in a
container that uses this machine's host name looks like one that crashed here,
so save the file there before you open it here.

## Damaged swap files

A notice says when a swap file could not be read in full. Lines that start with
`???` mark what is missing. The swap file stays after a save.
