# Processes tab

## Mental model

A tab that runs a folder's saved commands (dev servers, watchers), each in its own terminal, and lets the user add, edit and remove them. The list lives in the folder, in `.macaroni/processes.toml`, so it can be committed and shared; the terminals live in the app, per folder.

```
model:  TabKind::Processes, folder in Tab.cwd          (Command::OpenProcesses, TabSpec::Processes)
file:   processes.rs: read_text / parse / write        ([[process]] name, command, dir, start)
app:    App.processes: folder -> Group { list, runs: name -> Run { session, state }, text, error }
        App.process_tabs: TabId -> ProcessTab { selected, form }
        App.processes_as_tabs: list at the left, or tabs along the top (saved in session.json)
view:   view/processes_tab.rs: state, ProcessMessage, sync, starting/stopping, events, view
```

- **The model holds only the kind and the folder.** `OpenProcesses` emits nothing; `SavedTab.processes` saves the folder. Opening picks the workspace's folder, else the project the pane's folder is in, else that folder, else home (`App::open_processes_tab`).
- **Terminals belong to the folder, not the tab.** Two tabs for one folder show the same processes (each with its own selection and form). `App::processes_sync`, run at the end of every `App::apply` and in `events_ready`, makes a `Group` when a folder gets its first tab (reads the file, starts every `start = true` process) and ends it, killing its terminals, when the last tab goes. It does nothing until the session event channel exists, so at launch the restored tabs' processes start from `events_ready`.
- **Session ids come from their own range**, `PROCESS_IDS` (2^61) up to tmux's `PANE_IDS` (2^62); `App::is_process`. No model tab runs them, so `session_event` sends everything but `Wakeup` to `App::process_event` (command started, finished, shell exited, clipboard), `view_event` turns `Clicked` into selecting the tab (`process_clicked`), and a failed spawn lands in `process_failed` instead of titling a tab.
- **A process is a shell with its command typed in**, like a workspace's startup command: `start_process` queues `command\r` in `App.typeahead` and inserts a `Starting` with no tab, so `session_started` does the rest (typeahead, a resize that came meanwhile). It starts at `hidden_size` (or `FIRST_GRID`) until its view reports a size. The shell is `[shell]`'s; the env is the workspace's (of the folder's first tab) plus the control socket.
- **State comes from prompt marks**: `RunState::Running` at start and on `CommandStarted`, `Finished(exit)` on `CommandFinished`, `Ended` when the shell exits (its last screen stays), `Failed` when it couldn't start. A shell without OSC 133 (cmd) stays Running until it ends. No run is "Stopped". Stop drops the session (`end_session`), which kills it; one still starting is dropped when it comes up.
- **Keyboard, copy and find** reach the shown process through `App::focused_session` (`process_session`: the selected process's run, unless the form is open). Accessibility's `pane_session` does the same.

## The file (`processes.rs`)

- `[[process]]` tables: `name` (unique, not blank), `command`, optional `dir` (relative to the folder; blank is the folder) and `start`. `parse` rejects blank and repeated names.
- The tab writes the whole file (`write`, with a header comment), so the user's comments don't survive an edit made in the tab. `Group.text` is the text last read or written: `reload_processes` (opening, the Reload button, `Message::ProcessTick` every `PROCESS_TICK` while a processes tab is shown) does nothing when it's unchanged. A changed file replaces the list and stops runs whose name is gone; one that doesn't parse keeps the last good list and shows the error. Processes added by an outside edit don't start until asked.
- Open file writes the file first when there's none, then opens it with `open_text_file`.

## The view

- Bar: Add, the list/tabs switch (`ProcessMessage::ToggleLayout`, one flag for every processes tab), open the file, read it again. Then the list (`process_list`, rows with a state dot, name and command) or the strip (`process_strip`, a horizontal `thin_scrollbar` row), and the detail: the shown process's dot, name, state and command, its Start on open switch, Start or Restart, Stop, Edit and Remove, over its terminal (`terminal_view` with its session, the empty snapshot while starting so it still reports its size).
- The form (`process_form`) replaces the detail; adding saves the file and starts the process, editing changes it in place (a running one keeps its old command until restarted; a rename moves its run).
- Entry points: "Processes" in the new-tab menu, the `processes` action (no default shortcut; in the command palette), `reopen_tab`.

## Traps

- **`processes_sync` runs after every command**, so it must stay cheap: it walks the tabs and only reads files for folders it hasn't seen.
- **Ids must stay below `PANE_IDS`**: `is_tmux_pane` is `id >= PANE_IDS`.
- **Don't route process sessions through `App::spawn`**: it takes `first_command` and a picked shell meant for the next tab.
- Testing: `cargo test -p macaroni processes` (the file format) and `cargo test -p macaroni-core processes` (the model).
