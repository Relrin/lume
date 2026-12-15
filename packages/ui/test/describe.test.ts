import { readFileSync } from "node:fs";

import { describe, expect, it } from "vitest";

import type { Profile, ProfileList } from "../src/core/types.ts";
import {
  describePane,
  paneLabel,
  runsAgent,
  type DescribeContext,
  type PaneFacts,
} from "../src/events/describe.ts";
import {
  distributionIcon,
  iconChoices,
  plainIcon,
  PROGRAM_ICONS,
  programIcon,
} from "../src/events/programs.ts";
import { PLAIN_TILE_COUNT, tileOf } from "../src/icons/tiles.ts";
import type { PaneReport } from "../src/events/store.ts";
import {
  homeShortened,
  isThisMachine,
  lastFolder,
  localPlace,
  parseFileUrl,
  windowsPath,
} from "../src/events/where.ts";
import { TEXT_MAX_BYTES } from "../src/limits.ts";
import { PaneLooks } from "../src/panes/looks.ts";
import { DEFAULT_APPEARANCE } from "../src/theme.ts";

const MACHINE = { name: "Relrin", home: "C:\\Users\\Lymevyr" };
const UNIX = { name: "box.local", home: "/home/me" };

function profile(id: string, name: string, launcher: Profile["launcher"], more = {}): Profile {
  return { id, name, launcher, hidden: false, origin: "generated", ...more };
}

const PROFILES: ProfileList = {
  revision: 1,
  default: null,
  notes: [],
  looked: true,
  profiles: [
    profile("auto.wsl.Ubuntu", "Ubuntu", { type: "wsl", distro: "Ubuntu" }),
    profile("auto.ssh.box", "box", { type: "ssh", host: "box" }),
    profile("work", "Work", { type: "ssh", host: "10.0.4.21", user: "mira" }),
  ],
};

const WINDOWS: DescribeContext = {
  machine: MACHINE,
  windows: true,
  profiles: PROFILES,
  icons: new Map(),
};

const NO_FACTS: PaneFacts = { name: null, startCwd: null, launcher: null, profile: null };

function report(more: Partial<PaneReport> = {}): PaneReport {
  return { session: "s", statuses: [], activity: "idle", ...more };
}

const PWSH = {
  type: "shell",
  program: "C:\\Program Files\\PowerShell\\7\\pwsh.exe",
  args: [],
  login: false,
} as const;

describe("reading where a shell says it is", () => {
  it("reads a file URL as the core does", () => {
    expect(parseFileUrl("file://Relrin/C:/Users/Lymevyr")).toEqual({
      host: "Relrin",
      path: "/C:/Users/Lymevyr",
    });
    expect(parseFileUrl("FILE:///home/me/a%20b%C3%A9")).toEqual({
      host: "",
      path: "/home/me/a bé",
    });
    expect(parseFileUrl("file://box")).toBeUndefined();
    expect(parseFileUrl("http://box/x")).toBeUndefined();
    // A percent sign that begins no encoding, and a control character, refuse it.
    expect(parseFileUrl("file://box/100%")).toBeUndefined();
    expect(parseFileUrl("file://box/a%0Ab")).toBeUndefined();
    expect(parseFileUrl("file://box/%FF")).toBeUndefined();
  });

  it("knows this machine by its short name, without case, and by no name", () => {
    expect(isThisMachine("", MACHINE, true)).toBe(true);
    expect(isThisMachine("localhost", MACHINE, true)).toBe(true);
    expect(isThisMachine("relrin.corp.example", MACHINE, true)).toBe(true);
    expect(isThisMachine("other", MACHINE, true)).toBe(false);
    const long = { name: "ABCDEFGHIJKLMNO", home: null };
    expect(isThisMachine("abcdefghijklmnopq", long, true)).toBe(true);
    expect(isThisMachine("abcdefghijklmnopq", long, false)).toBe(false);
    expect(isThisMachine("x", { name: null, home: null }, false)).toBe(false);
  });

  it("writes a drive's path as Windows does, and shortens the home folder", () => {
    expect(windowsPath("/c:/Users/me")).toBe("C:\\Users\\me");
    expect(windowsPath("/C:")).toBe("C:\\");
    expect(windowsPath("/usr/bin")).toBeUndefined();
    expect(homeShortened("c:\\users\\lymevyr\\src", MACHINE.home, true)).toBe("~\\src");
    expect(homeShortened("C:\\Users\\Lymevyr", MACHINE.home, true)).toBe("~");
    expect(homeShortened("C:\\Users\\Lymevyrx", MACHINE.home, true)).toBe("C:\\Users\\Lymevyrx");
    expect(homeShortened("/home/me/src", "/home/me", false)).toBe("~/src");
    expect(homeShortened("/home/Me/src", "/home/me", false)).toBe("/home/Me/src");
    expect(lastFolder("~\\src\\lume")).toBe("lume");
    expect(lastFolder("~")).toBe("~");
    expect(lastFolder("/")).toBe("/");
    expect(lastFolder("devbox:/srv/app")).toBe("app");
    expect(lastFolder("devbox:/")).toBe("devbox");
    expect(lastFolder("C:\\")).toBe("C:");
  });

  it("shows only what is seen of a report, and only so much of it", () => {
    expect(parseFileUrl("file://box/a%E2%80%AEtxt.exe")?.path).toBe("/atxt.exe");
    expect(parseFileUrl("file://box/a\u200bb")?.path).toBe("/ab");
    expect(parseFileUrl(`file://box/${"x".repeat(5000)}`)?.path).toHaveLength(TEXT_MAX_BYTES);
    expect(localPlace("file://dev\u202ebox/srv", MACHINE, true)).toEqual({
      elsewhere: "devbox",
      path: "/srv",
    });
    // A machine is compared as it is named: with nothing of its name to be seen, it is
    // still not this one.
    const unseen = report({ cwd: "file://\u200b/srv" });
    expect(describePane(unseen, NO_FACTS, WINDOWS).where).toBe(":/srv");
    expect(localPlace("file://Rel\u200brin/C:/x", MACHINE, true)?.elsewhere).toBe("Relrin");
  });

  it("reads a report from another machine in a local pane as that machine's", () => {
    expect(localPlace("file://devbox/srv/app", MACHINE, true)).toEqual({
      elsewhere: "devbox",
      path: "/srv/app",
    });
    expect(localPlace("file://Relrin/C:/x", MACHINE, true)).toEqual({
      elsewhere: null,
      path: "C:\\x",
    });
    expect(localPlace("file://Relrin/usr", MACHINE, true)).toBeUndefined();
  });
});

describe("what a pane is called and where it is", () => {
  it("names a local shell after the program that has its terminal", () => {
    const at = report({
      launcher: PWSH,
      cwd: "file://Relrin/C:/Users/Lymevyr/src/lume",
    });
    const idle = describePane(at, NO_FACTS, WINDOWS);
    expect(idle).toMatchObject({
      kind: "shell",
      name: "pwsh",
      icon: "terminal",
      where: "~\\src\\lume",
    });
    expect(idle.whereInFull).toBe("C:\\Users\\Lymevyr\\src\\lume");
    expect(paneLabel(idle)).toBe("pwsh · lume");

    const editing = describePane(
      {
        ...at,
        foreground: { pid: 9, name: "nvim.exe" },
        command: { state: "running", command: "nvim" },
      },
      NO_FACTS,
      WINDOWS,
    );
    // An editor is worked in, not waited for: it is named, and not marked as running.
    expect(editing).toMatchObject({ name: "nvim", icon: "neovim", running: false });
  });

  it("marks as running what comes to an end, not what the user works in", () => {
    const at = report({ launcher: { type: "shell", program: "pwsh.exe", args: [], login: false } });
    const describe = (name: string, command: string) =>
      describePane(
        { ...at, foreground: { pid: 9, name }, command: { state: "running", command } },
        NO_FACTS,
        WINDOWS,
      );
    expect(describe("cargo.exe", "cargo build")).toMatchObject({ name: "cargo", running: true });
    expect(describe("git.exe", "git push")).toMatchObject({ running: true });
    // A coding agent left open is the shell's command for hours.
    expect(describe("claude.exe", "claude")).toMatchObject({ name: "claude", running: false });
    expect(describe("codex", "codex")).toMatchObject({ running: false });
    expect(describe("btop", "btop")).toMatchObject({ running: false });
    expect(describe("ssh.exe", "ssh devbox")).toMatchObject({ running: false });
    // Told by the command line alone, where only the shell is seen.
    expect(describe("pwsh.exe", "claude --resume abc")).toMatchObject({
      name: "claude",
      running: false,
    });
    expect(describe("pwsh.exe", "cargo test")).toMatchObject({ name: "cargo", running: true });
  });

  it("names a program a person works in by its command line when a script runtime is seen", () => {
    const at = report({ launcher: { type: "shell", program: "pwsh.exe", args: [], login: false } });
    const describe = (name: string, command: string) =>
      describePane(
        { ...at, foreground: { pid: 9, name }, command: { state: "running", command } },
        NO_FACTS,
        WINDOWS,
      );
    // An agent installed as a script runs under what runs the script.
    expect(describe("node.exe", "claude --resume abc")).toMatchObject({
      name: "claude",
      icon: "claude",
      running: false,
    });
    expect(describe("python3", "aider")).toMatchObject({ name: "aider", icon: "agent" });
    // Anything else a runtime runs is the runtime's, as it is seen.
    expect(describe("node.exe", "npm run dev")).toMatchObject({ name: "node", icon: "node" });
    expect(describe("node.exe", "node server.js")).toMatchObject({ name: "node" });
    // And what is seen is believed where it is no runtime.
    expect(describe("cargo.exe", "claude")).toMatchObject({ name: "cargo" });
  });

  it("takes the command line's program when only the shell is seen to run", () => {
    const gitBash = {
      type: "shell",
      program: "C:\\Program Files\\Git\\bin\\bash.exe",
      args: ["--login", "-i"],
      login: false,
    } as const;
    // Under Git for Windows a program loses its parent as it starts, so the shell is
    // all that is seen below the terminal.
    const lost = describePane(
      report({
        launcher: gitBash,
        foreground: { pid: 2, name: "bash" },
        command: { state: "running", command: "vim -i NONE notes.md" },
      }),
      NO_FACTS,
      WINDOWS,
    );
    expect(lost).toMatchObject({ name: "vim", icon: "vim", running: false });
    // A program that is seen is what is named, whatever the command line says.
    const seen = describePane(
      report({
        launcher: gitBash,
        foreground: { pid: 3, name: "less.exe" },
        command: { state: "running", command: "git log" },
      }),
      NO_FACTS,
      WINDOWS,
    );
    expect(seen.name).toBe("less");
    // A shell the pane did not name is known by its name too.
    const unnamed = describePane(
      report({
        launcher: { type: "shell", program: "", args: [], login: false },
        foreground: { pid: 4, name: "pwsh" },
        command: { state: "running", command: "cargo build" },
      }),
      NO_FACTS,
      WINDOWS,
    );
    expect(unnamed.name).toBe("cargo");
    // At the prompt the shell is the name.
    expect(
      describePane(
        report({
          launcher: gitBash,
          foreground: { pid: 2, name: "bash" },
          command: { state: "finished", exit: 0 },
        }),
        NO_FACTS,
        WINDOWS,
      ).name,
    ).toBe("bash");
  });

  it("keeps a pane started straight into an agent that agent's, whatever runs in it", () => {
    const agent = {
      type: "shell",
      program: "C:\\Users\\me\\.local\\bin\\claude.exe",
      args: ["--resume", "abc"],
      login: false,
    } as const;
    // A shell the agent runs for a tool or its status line says that a command began.
    for (const foreground of ["claude", "bash"]) {
      const described = describePane(
        report({
          launcher: agent,
          foreground: { pid: 5, name: foreground },
          command: { state: "running", command: "git status --short" },
        }),
        NO_FACTS,
        WINDOWS,
      );
      expect(described.running).toBe(false);
    }
    expect(
      describePane(
        report({
          launcher: agent,
          foreground: { pid: 5, name: "claude" },
          command: { state: "running", command: "git status --short" },
        }),
        NO_FACTS,
        WINDOWS,
      ),
    ).toMatchObject({ name: "claude", running: false });
  });

  it("knows the panes a coding agent runs in, here and in a distribution", () => {
    const wsl = { ...NO_FACTS, profile: "auto.wsl.Ubuntu" };
    const agentIn = (more: Partial<PaneReport>, facts: PaneFacts = NO_FACTS) => {
      const together = runsAgent(report(more), facts, PROFILES);
      expect(describePane(report(more), facts, WINDOWS).agent).toBe(together);
      return together;
    };
    // Typed at a distribution's prompt: its shell says so, and the program in front is wsl.
    expect(
      agentIn(
        {
          profile: "auto.wsl.Ubuntu",
          foreground: { pid: 3, name: "wsl" },
          command: { state: "running", command: "claude --model opus" },
        },
        wsl,
      ),
    ).toBe(true);
    expect(agentIn({ profile: "auto.wsl.Ubuntu", foreground: { pid: 3, name: "wsl" } }, wsl)).toBe(
      false,
    );
    // Started in a distribution in place of its shell.
    expect(agentIn({ launcher: { type: "wsl", distro: "Ubuntu", command: ["claude"] } })).toBe(
      true,
    );
    // Started straight into one here, and typed here.
    expect(
      agentIn({
        launcher: { type: "shell", program: "C:\\bin\\codex.exe", args: [], login: false },
      }),
    ).toBe(true);
    expect(agentIn({ launcher: PWSH, foreground: { pid: 4, name: "claude" } })).toBe(true);
    expect(
      agentIn({
        launcher: PWSH,
        foreground: { pid: 4, name: "node" },
        command: { state: "running", command: "gemini" },
      }),
    ).toBe(true);
    // Not an editor, not a shell, and not once it ended.
    expect(agentIn({ launcher: PWSH, foreground: { pid: 4, name: "nvim" } })).toBe(false);
    expect(agentIn({ launcher: PWSH })).toBe(false);
    expect(
      agentIn({ launcher: PWSH, foreground: { pid: 4, name: "claude" }, exit: { code: 0 } }),
    ).toBe(false);
  });

  it("falls back to where the pane started, and to a plain word", () => {
    const started = describePane(
      report(),
      { ...NO_FACTS, startCwd: "C:\\Users\\Lymevyr" },
      WINDOWS,
    );
    expect(started).toMatchObject({ name: "Terminal", where: "~" });
    expect(paneLabel(started)).toBe("Terminal · ~");
    expect(paneLabel(describePane(report(), NO_FACTS, WINDOWS))).toBe("Terminal");
  });

  it("puts the name the user gave first, and keeps the picture of what runs", () => {
    const named = describePane(
      report({ foreground: { pid: 1, name: "btop" } }),
      { ...NO_FACTS, name: "Watching" },
      WINDOWS,
    );
    expect(named).toMatchObject({ name: "Watching", icon: "monitor" });
  });

  it("names a distribution's pane after its command, or its profile, and says where", () => {
    const facts = { ...NO_FACTS, profile: "auto.wsl.Ubuntu" };
    // The core says what the session runs; the pane itself may not.
    const idle = describePane(
      report({
        profile: "auto.wsl.Ubuntu",
        cwd: "file://Relrin/home/relrin",
        foreground: { pid: 3, name: "wsl" },
      }),
      facts,
      WINDOWS,
    );
    expect(idle).toMatchObject({
      kind: "wsl",
      name: "Ubuntu",
      icon: "ubuntu",
      where: "/home/relrin",
    });
    const running = describePane(
      report({
        launcher: { type: "wsl", distro: "Ubuntu" },
        cwd: "file://Relrin/home/relrin",
        command: { state: "running", command: "vim notes.md" },
      }),
      NO_FACTS,
      WINDOWS,
    );
    expect(running).toMatchObject({ name: "vim", icon: "vim", where: "Ubuntu:/home/relrin" });
  });

  it("shows another machine's place with its name, and its title before it says", () => {
    const ssh = { type: "ssh", host: "box" } as const;
    const quiet = describePane(report({ launcher: ssh, title: "me@box: ~" }), NO_FACTS, WINDOWS);
    expect(quiet).toMatchObject({ kind: "ssh", name: "box", icon: "remote", where: "me@box: ~" });
    const there = describePane(
      report({ launcher: ssh, profile: "work", cwd: "file://box/srv/app" }),
      NO_FACTS,
      WINDOWS,
    );
    expect(there).toMatchObject({ name: "Work", where: "box:/srv/app" });
  });

  it("passes over a title that is only the client's path, and names the host instead", () => {
    const box = { type: "ssh", host: "lumebox", user: "lume" } as const;
    const quiet = describePane(
      report({ launcher: box, profile: "work", title: "C:\\WINDOWS\\System32\\OpenSSH\\ssh.exe" }),
      NO_FACTS,
      WINDOWS,
    );
    expect(quiet).toMatchObject({ name: "Work", where: "lume@lumebox" });
    expect(paneLabel(quiet)).toBe("Work · lume@lumebox");
    // Named after the host already, it says nothing more.
    const bare = describePane(
      report({ launcher: { type: "ssh", host: "box" }, title: "/usr/bin/ssh.exe" }),
      NO_FACTS,
      WINDOWS,
    );
    expect(bare).toMatchObject({ name: "box", where: "" });
  });

  it("says how a command ended and what a program reports", () => {
    const failed = describePane(
      report({ command: { state: "finished", exit: 3 } }),
      NO_FACTS,
      WINDOWS,
    );
    expect(failed.failed).toBe(3);
    expect(
      describePane(report({ command: { state: "finished", exit: 0 } }), NO_FACTS, WINDOWS).failed,
    ).toBeNull();
    const busy = describePane(
      report({
        statuses: [
          { state: "done", id: "a", message: "built" },
          { state: "working", id: "b" },
          { state: "blocked", id: "c", kind: "question", message: "Allow?" },
          { state: "idle", id: "d" },
        ],
      }),
      NO_FACTS,
      WINDOWS,
    );
    expect(busy.status).toEqual({ state: "blocked", label: "Waiting on you", tooltip: "Allow?" });
    const done = describePane(
      report({ statuses: [{ state: "done", title: "tests" }] }),
      NO_FACTS,
      WINDOWS,
    );
    expect(done.status).toEqual({ state: "done", label: "Finished", tooltip: "tests" });
    expect(
      describePane(report({ statuses: [{ state: "idle" }] }), NO_FACTS, WINDOWS).status,
    ).toBeNull();
  });

  it("says how a connection ended and offers to connect again", () => {
    const lost = describePane(
      report({
        launcher: { type: "ssh", host: "box" },
        disconnected: { reason: "connection_lost", detail: "Broken pipe" },
        exit: { code: 255 },
        statuses: [{ state: "working" }],
      }),
      NO_FACTS,
      WINDOWS,
    );
    expect(lost.ended).toEqual({
      reason: "Connection lost",
      detail: "Broken pipe",
      again: "reconnect",
    });
    expect(lost.status).toBeNull();
    const remoteExit = describePane(
      report({
        launcher: { type: "ssh", host: "box" },
        disconnected: { reason: "exited" },
        exit: { code: 7 },
      }),
      NO_FACTS,
      WINDOWS,
    );
    expect(remoteExit.ended?.reason).toBe("Ended with code 7");
    const local = describePane(report({ exit: { signal: 9 } }), NO_FACTS, WINDOWS);
    expect(local.ended).toEqual({ reason: "Ended by signal 9", detail: null, again: "restart" });
  });

  it("says of a server's terminal that it is the server's", () => {
    const served = { ...NO_FACTS, server: "devbox" };
    const idle = describePane(
      report({
        cwd: "file:///srv/app",
        foreground: { pid: 4, name: "bash" },
      }),
      served,
      WINDOWS,
    );
    expect(idle).toMatchObject({
      kind: "rex",
      name: "bash",
      icon: "remote",
      where: "devbox:/srv/app",
      whereInFull: "devbox:/srv/app",
    });
    expect(paneLabel(idle)).toBe("bash · app");
    // A program of the server's has its own tile.
    const editing = report({ foreground: { pid: 4, name: "nvim" } });
    expect(describePane(editing, served, WINDOWS)).toMatchObject({ icon: "neovim" });
    // Nothing says where: it is at least on the server.
    const bare = describePane(report(), served, WINDOWS);
    expect(bare).toMatchObject({ name: "Terminal", icon: "remote", where: "devbox" });
    expect(paneLabel(bare)).toBe("Terminal · devbox");
  });

  it("never says of a server's terminal that it is somewhere here", () => {
    const facts = {
      ...NO_FACTS,
      server: "devbox",
      startCwd: "C:\\Users\\Lymevyr\\src",
      launcher: PWSH,
      profile: "auto.wsl.Ubuntu",
    };
    // Whatever it says of itself: this machine's name, its folders, what it was started as.
    for (const host of ["", "localhost", "Relrin"]) {
      const said = describePane(
        report({
          cwd: `file://${host}/C:/Users/Lymevyr/src`,
          launcher: { type: "wsl", distro: "Ubuntu" },
          profile: "work",
        }),
        facts,
        WINDOWS,
      );
      expect(said).toMatchObject({
        kind: "rex",
        name: "Terminal",
        where: "devbox:C:\\Users\\Lymevyr\\src",
        whereInFull: "devbox:C:\\Users\\Lymevyr\\src",
      });
    }
    expect(describePane(report(), facts, WINDOWS).where).toBe("devbox");
    const unix = { ...WINDOWS, machine: UNIX, windows: false };
    expect(
      describePane(report({ cwd: "file://box/home/me" }), { ...NO_FACTS, server: "nas" }, unix)
        .where,
    ).toBe("nas:/home/me");
  });

  it("reads Unix paths on a Unix machine", () => {
    const unix = { ...WINDOWS, machine: UNIX, windows: false };
    const shell = { type: "shell", program: "/bin/zsh", args: [], login: true } as const;
    expect(
      describePane(report({ launcher: shell, cwd: "file://box/home/me/src" }), NO_FACTS, unix),
    ).toMatchObject({ name: "zsh", where: "~/src" });
  });
});

describe("the pictures of programs", () => {
  it("knows programs by name, without folder, .exe or case, and lets the user choose", () => {
    expect(programIcon("C:\\Tools\\LazyGit.EXE", new Map())).toBe("git");
    expect(programIcon("unheard-of", new Map())).toBeUndefined();
    const choices = iconChoices({ "Unheard-Of.exe": "agent", vim: "files", bad: "sparkles", n: 3 });
    expect([...choices]).toEqual([
      ["unheard-of", "agent"],
      ["vim", "files"],
    ]);
    expect(programIcon("vim", choices)).toBe("files");
    const named = describePane(report({ foreground: { pid: 1, name: "unheard-of" } }), NO_FACTS, {
      ...WINDOWS,
      icons: choices,
    });
    expect(named.icon).toBe("agent");
  });

  it("know well-known programs by their own tiles, through versions and other names", () => {
    const none = new Map();
    expect(programIcon("python3.12", none)).toBe("python");
    expect(programIcon("C:\\Tools\\Codex.EXE", none)).toBe("agent");
    expect(programIcon("claude", none)).toBe("claude");
    expect(programIcon("redis-cli", none)).toBe("redis");
    expect(programIcon("npx", none)).toBe("node");
    expect(programIcon("nvim", none)).toBe("neovim");
    expect(programIcon("pwsh", none)).toBe("terminal");
    expect(programIcon("zsh", none)).toBe("terminal");
    expect(programIcon("zsh", new Map([["zsh", "zsh"]]))).toBe("zsh");
    expect(programIcon("tmux", none)).toBe("tmux");
    expect(programIcon("hg", none)).toBe("mercurial");
    expect(programIcon("lazygit", none)).toBe("git");
    expect(programIcon("cursor-agent", none)).toBe("cursor");
    expect(programIcon("mongosh", none)).toBe("mongodb");
    expect(programIcon("clickhouse-client", none)).toBe("clickhouse");
    expect(programIcon("tofu", none)).toBe("opentofu");
    expect(programIcon("Rscript", none)).toBe("r");
    expect(programIcon("r2", none)).toBeUndefined();
    expect(programIcon("podman", none)).toBe("container");
    expect(distributionIcon("Ubuntu-24.04")).toBe("ubuntu");
    expect(distributionIcon("openSUSE-Leap-15.6")).toBe("opensuse");
    expect(distributionIcon("docker-desktop")).toBe("docker");
    expect(distributionIcon("MyDistro")).toBeUndefined();
  });

  it("take what a program says it is before its name, but after the user's choice", () => {
    expect(programIcon("node", new Map(), "claude-code")).toBe("claude");
    expect(programIcon("node", new Map(), "unheard-of")).toBe("node");
    expect(programIcon("node", new Map([["node", "files"]]), "claude-code")).toBe("files");
    const said = describePane(
      report({
        foreground: { pid: 1, name: "node" },
        statuses: [{ state: "working", app: "claude-code" }],
      }),
      NO_FACTS,
      WINDOWS,
    );
    expect(said.icon).toBe("claude");
    // At the prompt, what a program said before it ended no longer names the pane.
    const back = describePane(
      report({
        foreground: { pid: 1, name: "pwsh" },
        statuses: [{ state: "done", app: "claude-code" }],
      }),
      NO_FACTS,
      WINDOWS,
    );
    expect(back.icon).toBe("terminal");
  });

  it("give a program known to nothing a plain tile, the same one for its name each time", () => {
    const sleep = plainIcon("sleep");
    expect(sleep).toBe(plainIcon("C:\\bin\\SLEEP.exe"));
    expect(Number(sleep.slice("plain-".length))).toBeLessThan(PLAIN_TILE_COUNT);
    const names = ["sleep", "make", "ffmpeg", "terraform", "jq", "curl", "wget", "tar"];
    expect(new Set(names.map(plainIcon)).size).toBeGreaterThan(1);
    const pane = describePane(report({ foreground: { pid: 1, name: "sleep" } }), NO_FACTS, WINDOWS);
    expect(pane.icon).toBe(sleep);
    expect(tileOf(sleep).glyph).toEqual({ kind: "line", name: "terminal" });
  });

  it("are the picture a pane was given, before what runs in it says", () => {
    const pictures = {
      has: (key: string) => key === "some.plugin:mark",
      ofView: (plugin: string, view: string) =>
        plugin === "some.plugin" && view === "chat" ? { glyph: "bot" } : undefined,
    };
    const context = { ...WINDOWS, pictures };
    const running = report({ foreground: { pid: 1, name: "node" } });
    const given = (icon: string | null, view: PaneFacts["view"] = null) =>
      describePane(running, { ...NO_FACTS, icon, view }, context).icon;
    expect(given(null)).toBe("node");
    // A tile by its name, or a plugin's own picture that is there.
    expect(given("claude")).toBe("claude");
    expect(given("image:some.plugin:mark")).toBe("image:some.plugin:mark");
    // What names nothing there is leaves the pane as it would be.
    expect(given("image:some.plugin:gone")).toBe("node");
    expect(given("unheard-of")).toBe("node");
    expect(given("plain-3")).toBe("node");
    expect(given("glyph:bot")).toBe("node");
    // A view comes with its own picture, which one the pane was given goes before.
    const chat = { plugin: "some.plugin", view: "chat" };
    expect(given(null, chat)).toBe("glyph:bot");
    expect(given("claude", chat)).toBe("claude");
    expect(given(null, { plugin: "some.plugin", view: "other" })).toBe("node");
    // Without plugins there are no pictures.
    expect(
      describePane(running, { ...NO_FACTS, icon: "image:some.plugin:mark" }, WINDOWS).icon,
    ).toBe("node");
  });

  it("are drawn with a glyph that exists and a colour", () => {
    for (const id of [...PROGRAM_ICONS, plainIcon("x")]) {
      const tile = tileOf(id);
      expect(tile.background, id).not.toBe("");
      expect(tile.ink, id).not.toBe("");
    }
    expect(tileOf("claude")).toMatchObject({ glyph: { kind: "brand", name: "claude" } });
  });

  it("are the ones the configuration can name", () => {
    interface Schema {
      readonly properties: {
        readonly appearance: {
          readonly properties: {
            readonly "program-icons": {
              readonly additionalProperties: {
                readonly oneOf: readonly { readonly const: string }[];
              };
            };
          };
        };
      };
    }
    const schema = JSON.parse(
      readFileSync(new URL("../../../schemas/config.schema.json", import.meta.url), "utf8"),
    ) as Schema;
    const icons = schema.properties.appearance.properties["program-icons"].additionalProperties;
    expect(icons.oneOf.map((one) => one.const)).toEqual([...PROGRAM_ICONS]);
  });
});

describe("a pane's own look", () => {
  const themed: ProfileList["looks"] = {};

  it("is the window's when the profile asks for nothing, and the same object each time", () => {
    const looks = new PaneLooks();
    expect(looks.of(DEFAULT_APPEARANCE, undefined, themed)).toBe(DEFAULT_APPEARANCE);
    const big = profile("big", "Big", PWSH, { font_size: 20 });
    const once = looks.of(DEFAULT_APPEARANCE, big, themed);
    expect(once.fontSizePx).toBe(20);
    expect(looks.of(DEFAULT_APPEARANCE, big, themed)).toBe(once);
    // A theme the core could not find leaves the window's colours.
    const lost = profile("lost", "Lost", PWSH, { theme: "nowhere" });
    expect(looks.of(DEFAULT_APPEARANCE, lost, themed)).toBe(DEFAULT_APPEARANCE);
  });
});
