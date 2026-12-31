# tailpane
[![日本語](https://img.shields.io/badge/lang-日本語-red)](README.md)
[![English](https://img.shields.io/badge/lang-English-blue)](README.en.md)
[![Release](https://img.shields.io/github/v/release/aviscaerulea/tailpane)](https://github.com/aviscaerulea/tailpane/releases/latest)
[![License](https://img.shields.io/github/license/aviscaerulea/tailpane)](LICENSE)
[![Build](https://github.com/aviscaerulea/tailpane/actions/workflows/release.yml/badge.svg)](https://github.com/aviscaerulea/tailpane/actions/workflows/release.yml)

A Windows app that starts a long-running command, such as a server, and keeps streaming its output into a dedicated window.
It lives in the system tray and takes up neither a terminal nor the taskbar.
The executable is under 1MB, never uses the GPU, and uses no CPU while there is no output.
The app itself, not counting the server and other processes it starts, uses about 4 to 7MB of memory (for reference).

![A window showing the server log in color](docs/screenshot.png)

## Features

- Start and stop for you: Starts the server when launched, and stops it on exit
- Lives in the tray: When the window is closed, hides in the tray and keeps the server running
- Log view: Shows the output in color and scrolls along with new lines
- Bounded memory: When the log exceeds the set number of lines, removes the oldest lines
- Unobtrusive launch: Opens without taking the focus from the app you are typing in
- Reusable: Runs another server in another window when given a different settings file

## Installation

### Requirements

- Windows 11

### Steps

#### From the release ZIP

1. Download `tailpane-<version>-x64.zip` from the [release page](https://github.com/aviscaerulea/tailpane/releases/latest)
2. Extract it to any folder

To update, exit tailpane and then overwrite the files with the contents of the new ZIP.

#### From Scoop

```powershell
scoop bucket add aviscaerulea https://github.com/aviscaerulea/scoop-bucket
scoop install aviscaerulea/tailpane
```

To update, exit tailpane and then run `scoop update tailpane`.

#### Uninstall

After you remove the app, `%LOCALAPPDATA%\tailpane`, which records the window position and size, remains.
Delete it if you do not need it.

## Usage

Create a settings file for each server and pass it as the argument.

```bat
tailpane.exe D:\servers\sample.toml
```

To start it automatically when you sign in, put a shortcut with this command in the startup folder (`shell:startup`).

| Action | Result |
| --- | --- |
| Close or minimize the window | Hides in the tray (the server keeps running) |
| Click the tray icon | Opens the window |
| Right-click the tray icon and choose 「設定ファイルを開く」 (Open the settings file) | Opens the settings file in use with the default app |
| Right-click the tray icon and choose 「終了」 (Exit) | Stops the server and exits |
| Right-click the tray icon and choose the version at the top | Opens the GitHub page in the browser |
| Press F5, or launch again with the same settings file | Restarts the server in the same window |
| Drag, then Ctrl+C | Selects and copies the log |
| 「最新」 (Latest) button, or Ctrl+End | Returns to the end of the log and follows new lines (the button appears only while you are viewing past lines) |

To exit from the command line, pass `--quit` followed by the same settings file that you launched it with.

```bat
tailpane.exe --quit D:\servers\sample.toml
```

To wait until the server has stopped before going on, put `start /wait` in front of the command in Command Prompt, or run it with `Start-Process -Wait` in PowerShell.
If tailpane is launched or restarted while you wait, it keeps running and `--quit` exits with code 1.

## Configuration

Copy `tailpane.example.toml` and edit it. The file also describes every setting (in Japanese).

| Setting | Description |
| --- | --- |
| `[command] start` | Command that starts the server (required) |
| `[command] start_direct` | When `true`, runs `start` without Command Prompt to use about 10MB less memory |
| `[command] before` | Command to run before the start |
| `[command] stop` | Command that stops the server |
| `[window] title` | Window title |
| `[window] tray` | When `false`, appears in the taskbar instead of living in the tray, and exits when closed |
| `[log] font`, `font_size` | Font and text size of the log |
| `[log] max_lines` | Number of lines to keep |
| `[log] bold_pattern` | Regular expression that selects the lines to show in bold |
| `[log] bold_color` | Text color of the lines shown in bold |

## Limitations

- The output is read as UTF-8. Output in any other encoding is garbled
- Emoji in the output appear as square symbols when the chosen font does not have them
- When tailpane is force-terminated, for example from Task Manager, the command that stops the server is not run
- Settings files on a network path (such as `\\server\share`) are not supported. Keep them on a drive such as `C:`
