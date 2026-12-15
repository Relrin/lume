/**
 * What a pane is called, where it is and how it stands, as its header and its tab show
 * it.
 *
 * This is the one place that decides. It reads what the pane's session has reported,
 * what the layout says of the pane, and the profile the pane was started from, and says
 * what to show. It decides nothing else: a report is what a program printed.
 */

import type { IconRef, Machine, Profile, ProfileList } from "../core/types.ts";
import { pictureOf, pictureTile } from "../icons/tiles.ts";
import { findProfile } from "../profiles/store.ts";
import type { DisconnectReason, ExitStatus, Launcher, ProgramStatus } from "../transport/types.ts";
import type { Activity } from "./activity.ts";
import {
  distributionIcon,
  isAgent,
  isProgramIcon,
  isScriptRuntime,
  isShell,
  isWorkedIn,
  plainIcon,
  programIcon,
  programKey,
  type PaneIcon,
  type ProgramIcon,
} from "./programs.ts";
import type { PaneReport } from "./store.ts";
import { farPath, homeShortened, lastFolder, localPlace, parseFileUrl } from "./where.ts";

/** What a pane is called when nothing says what runs in it. */
export const UNTITLED_PANE = "Terminal";

/**
 * Where a pane's session runs: here, in a Linux distribution here, on another machine, or
 * on a Rex server.
 */
export type PaneKind = Launcher["type"] | "rex";

/** What the layout says of a pane. */
export interface PaneFacts {
  /** The name the user gave the pane, if they did. */
  readonly name: string | null;
  /** The directory the pane was started in. */
  readonly startCwd: string | null;
  /** What the pane says it runs, where it names it. */
  readonly launcher: Launcher | null;
  /** The profile the pane says it runs, where it names one. */
  readonly profile: string | null;
  /**
   * The picture the pane was given to be known by: the name of a tile, or `image:` and
   * the key of a plugin's picture.
   */
  readonly icon?: string | null;
  /** What the Rex server the pane's session is on is called, where it is on one. */
  readonly server?: string | null;
  /** The plugin's view the pane shows, where it shows one. */
  readonly view?: { readonly plugin: string; readonly view: string } | null;
}

/** The pictures plugins add, as describing a pane reads them. */
export interface PanePictures {
  /** Whether there is a picture under this key. */
  has(key: string): boolean;
  /** The picture a plugin's manifest gives one of its views. */
  ofView(plugin: string, view: string): IconRef | undefined;
}

/** What describing a pane reads besides the pane. */
export interface DescribeContext {
  readonly machine: Machine;
  /** Whether this machine writes its paths as Windows does. */
  readonly windows: boolean;
  readonly profiles: ProfileList | null;
  /** The user's own pictures for programs, by name. */
  readonly icons: ReadonlyMap<string, ProgramIcon>;
  /** The pictures plugins add, where the window has plugins. */
  readonly pictures?: PanePictures;
}

/** The status a program reported that a header shows. */
export interface StatusMark {
  readonly state: "blocked" | "error" | "working" | "done";
  readonly label: string;
  /** What the program said about it, where it said something. */
  readonly tooltip: string | null;
}

/** How a pane's program ended, and what may be done about it. */
export interface PaneEnd {
  readonly reason: string;
  /** The last words of the client that made the connection, where there were some. */
  readonly detail: string | null;
  /** Whether starting it again connects again, or starts a program again. */
  readonly again: "reconnect" | "restart";
}

/** A pane as its header and tab show it. */
export interface PaneDescription {
  readonly kind: PaneKind;
  /** What the pane is called. */
  readonly name: string;
  /** The tile for what runs in it. */
  readonly icon: PaneIcon;
  /** Where it is, shortened, or nothing when nothing says. */
  readonly where: string;
  /** Where it is in full. */
  readonly whereInFull: string;
  /**
   * Whether the shell is running a command line that will come to an end by itself:
   * not a program the user works in, such as an agent or an editor.
   */
  readonly running: boolean;
  /** The exit code of the command line that ended last, when it failed. */
  readonly failed: number | null;
  readonly status: StatusMark | null;
  /** How the pane's program ended, once it has. */
  readonly ended: PaneEnd | null;
  readonly activity: Activity;
  /** Whether another view of the same session decides the terminal's size. */
  readonly sizedElsewhere: boolean;
  /**
   * Whether a coding agent runs in it: the program it is named after is one, or the
   * pane was started as one.
   */
  readonly agent: boolean;
}

/** What each status is called, and how much it presses: the first that holds is shown. */
const STATUS_ORDER: readonly { readonly state: StatusMark["state"]; readonly label: string }[] = [
  { state: "blocked", label: "Waiting on you" },
  { state: "error", label: "Failed" },
  { state: "working", label: "Working" },
  { state: "done", label: "Finished" },
];

/** What each way a connection ends is called. */
const DISCONNECTS: Readonly<Record<Exclude<DisconnectReason, "exited">, string>> = {
  closed: "Connection closed",
  auth_failed: "Authentication failed",
  host_key: "Host key changed",
  unreachable: "Host unreachable",
  connection_lost: "Connection lost",
  failed: "Could not connect",
};

/** A program's name as it is shown: no folder, no `.exe`. */
export function programName(program: string): string {
  const base = program.split(/[\\/]/).at(-1) ?? program;
  return base.replace(/\.exe$/i, "");
}

/** The program a command line starts: its first word, without a folder. */
function commandProgram(command: string | undefined): string | undefined {
  const first = command?.trim().split(/\s+/)[0];
  return first ? programName(first) : undefined;
}

function launcherProgram(launcher: Launcher | undefined): string | undefined {
  if (launcher?.type !== "shell" || launcher.program.trim() === "") return undefined;
  return programName(launcher.program);
}

/** The program a distribution's pane was started with in place of its shell, if one. */
function wslCommandProgram(launcher: Launcher | undefined): string | undefined {
  if (launcher?.type !== "wsl") return undefined;
  const first = launcher.command?.[0]?.trim();
  return first ? programName(first) : undefined;
}

/**
 * Whether a pane runs a coding agent now, read from the same things its description is,
 * without the rest of the description: for what the keyboard and the mouse do there.
 */
export function runsAgent(
  report: PaneReport,
  facts: Pick<PaneFacts, "launcher" | "profile" | "server">,
  profiles: ProfileList | null,
): boolean {
  if (report.exit !== undefined || (facts.server ?? null) !== null) return false;
  const launcher =
    report.launcher ??
    facts.launcher ??
    findProfile(profiles, report.profile ?? facts.profile)?.launcher;
  const started = launcherProgram(launcher) ?? wslCommandProgram(launcher);
  if (started !== undefined && isAgent(started)) return true;
  const command = report.command;
  const typed = command?.state === "running" ? commandProgram(command.command) : undefined;
  if (typed !== undefined && isAgent(typed)) return true;
  const foreground = report.foreground ? programName(report.foreground.name) : undefined;
  if (foreground === undefined || launcher?.type === "wsl" || launcher?.type === "ssh")
    return false;
  // A program run as a script shows its runtime below the shell: the command line says more.
  return isAgent(foreground);
}

/** The status record that presses most, if a program has said anything. */
function statusMark(statuses: readonly ProgramStatus[]): StatusMark | null {
  for (const { state, label } of STATUS_ORDER) {
    // The newest record of a state is the one whose words are shown.
    const record = [...statuses].reverse().find((status) => status.state === state);
    if (record)
      return { state, label, tooltip: record.message ?? record.title ?? record.app ?? null };
  }
  return null;
}

/** How an exit status is said. */
function endedWith(status: ExitStatus | undefined): string {
  if (status === undefined || status === "unknown") return "Ended";
  if ("signal" in status) return `Ended by signal ${status.signal}`;
  return status.code === 0 ? "Ended" : `Ended with code ${status.code}`;
}

function ending(report: PaneReport, kind: PaneKind): PaneEnd | null {
  if (report.exit === undefined) return null;
  const disconnected = report.disconnected;
  const reason =
    disconnected && disconnected.reason !== "exited"
      ? DISCONNECTS[disconnected.reason]
      : endedWith(report.exit);
  return {
    reason,
    detail: disconnected?.detail ?? null,
    again: kind === "ssh" ? "reconnect" : "restart",
  };
}

/** Where a shell on this machine says it is, or where its pane was started. */
function localWhere(
  report: PaneReport,
  facts: PaneFacts,
  context: DescribeContext,
): { short: string; full: string } {
  const { machine, windows } = context;
  const place = report.cwd === undefined ? undefined : localPlace(report.cwd, machine, windows);
  if (place && place.elsewhere !== null) {
    const full = `${place.elsewhere}:${place.path}`;
    return { short: full, full };
  }
  const path = place?.path ?? facts.startCwd;
  if (!path) return { short: "", full: "" };
  return { short: homeShortened(path, machine.home, windows), full: path };
}

/**
 * Whether a title is only the path of a program here: what the console calls a window
 * whose program has given it no title of its own.
 */
function isProgramPath(title: string): boolean {
  return /^([A-Za-z]:[\\/]|\/).*\.exe$/i.test(title.trim());
}

/** Where a shell on another machine, or in a distribution, says it is. */
function remoteWhere(
  report: PaneReport,
  facts: PaneFacts,
  launcher: Extract<Launcher, { type: "wsl" | "ssh" }>,
  place: string,
  named: boolean,
): { short: string; full: string } {
  const parsed = report.cwd === undefined ? undefined : parseFileUrl(report.cwd);
  // A distribution's pane starts where it was asked to; another machine's, wherever
  // that machine puts it.
  const path = parsed?.path ?? (launcher.type === "wsl" ? facts.startCwd : null);
  if (!path) {
    const title = report.title ?? "";
    if (title !== "" && !isProgramPath(title)) return { short: title, full: title };
    // Nothing says where: another machine is at least called by its name.
    const host =
      launcher.type === "ssh" && !named
        ? `${launcher.user === undefined ? "" : `${launcher.user}@`}${launcher.host}`
        : "";
    return { short: host, full: host };
  }
  const full = `${place}:${path}`;
  return { short: named ? path : full, full };
}

/**
 * Where a shell on a Rex server says it is. However it says it, it is a place of the
 * server's: none of it is this machine's, whatever machine the report names.
 */
function servedWhere(report: PaneReport, server: string): { short: string; full: string } {
  const path = report.cwd === undefined ? undefined : farPath(report.cwd);
  const full = path === undefined ? server : `${server}:${path}`;
  return { short: full, full };
}

/** What the program a pane runs last said it is, where it said. */
function appOf(statuses: readonly ProgramStatus[]): string | undefined {
  return statuses.findLast((status) => status.app !== undefined && status.app !== "")?.app;
}

/**
 * The tile for what runs in a pane. A program other than a shell is known by what it
 * says it is or by its name, and given a plain tile when neither is known; a shell at
 * its prompt shows where it runs: here, in a distribution, or on another machine or a
 * server.
 */
function paneIcon(
  program: string | undefined,
  launcher: Launcher | undefined,
  served: boolean,
  statuses: readonly ProgramStatus[],
  context: DescribeContext,
): PaneIcon {
  if (program !== undefined) {
    const shell = isShell(program);
    const known = programIcon(program, context.icons, shell ? undefined : appOf(statuses));
    if (known && !(served && shell && known === "terminal")) return known;
    if (!shell) return plainIcon(program);
  }
  if (served) return "remote";
  if (launcher?.type === "wsl") return distributionIcon(launcher.distro) ?? "terminal";
  return launcher?.type === "ssh" ? "remote" : "terminal";
}

/**
 * The picture a pane is known by whatever runs in it: the one it was given, where that
 * names a tile or a picture there is, or else the one the view it shows comes with.
 */
function givenIcon(facts: PaneFacts, context: DescribeContext): PaneIcon | undefined {
  const given = facts.icon ?? "";
  if (isProgramIcon(given)) return given;
  const picture = pictureOf(given);
  if (picture !== undefined && "image" in picture && context.pictures?.has(picture.image)) {
    return pictureTile(picture);
  }
  const view = facts.view;
  const own = view ? context.pictures?.ofView(view.plugin, view.view) : undefined;
  return own === undefined ? undefined : pictureTile(own);
}

/** Describes a pane. */
export function describePane(
  report: PaneReport,
  facts: PaneFacts,
  context: DescribeContext,
): PaneDescription {
  const server = facts.server ?? null;
  // What a server runs is no profile of this machine's, and nothing started from here.
  const profile: Profile | undefined =
    server === null ? findProfile(context.profiles, report.profile ?? facts.profile) : undefined;
  const launcher =
    server === null ? (report.launcher ?? facts.launcher ?? profile?.launcher) : undefined;
  const kind: PaneKind = server === null ? (launcher?.type ?? "shell") : "rex";
  const command = report.command;
  const running = command?.state === "running" && report.exit === undefined;

  let program: string | undefined;
  let name: string;
  let where: { short: string; full: string };
  // A pane started straight into a program the user works in, such as an agent, is
  // that program's: the commands it runs in shells of its own, which may report
  // themselves, are its business, not the pane's.
  let ownWorkedIn = false;
  if (launcher?.type === "wsl" || launcher?.type === "ssh") {
    const place = launcher.type === "wsl" ? launcher.distro : launcher.host;
    program = running ? commandProgram(command.command) : undefined;
    name = program ?? profile?.name ?? place;
    where = remoteWhere(report, facts, launcher, place, name === place);
  } else {
    const foreground = report.foreground ? programName(report.foreground.name) : undefined;
    const shell = launcherProgram(launcher);
    ownWorkedIn = shell !== undefined && isWorkedIn(shell);
    // A program a shell runs is not always found below it: under Git for Windows it
    // loses its parent as it starts. While the shell says it runs a command line and
    // nothing but a shell is seen, the command line says what runs.
    const onlyShellSeen =
      foreground === undefined ||
      (shell === undefined ? isShell(foreground) : programKey(foreground) === programKey(shell));
    const typed = running ? commandProgram(command.command) : undefined;
    // A program a person works in is often a script: what is seen below the shell is
    // then what runs the script, and the command line says what the pane is for.
    const scripted =
      typed !== undefined &&
      foreground !== undefined &&
      isScriptRuntime(foreground) &&
      isWorkedIn(typed);
    const commanded = !ownWorkedIn && (onlyShellSeen || scripted) ? typed : undefined;
    program = commanded ?? foreground ?? shell;
    name = program ?? profile?.name ?? UNTITLED_PANE;
    where = server === null ? localWhere(report, facts, context) : servedWhere(report, server);
  }

  const icon =
    givenIcon(facts, context) ??
    paneIcon(program, launcher, server !== null, report.statuses, context);
  const failed =
    !running && command?.state === "finished" && command.exit !== undefined && command.exit !== 0
      ? command.exit
      : null;
  const ended = ending(report, kind);
  return {
    kind,
    name: facts.name ?? name,
    icon,
    where: where.short,
    whereInFull: where.full,
    // A program the user works in is not something that is running to its end: an
    // agent or an editor left open says nothing is under way. What such a program is
    // doing, it says itself, and that is shown as its status.
    running: running && !ownWorkedIn && !(program !== undefined && isWorkedIn(program)),
    failed: ended ? null : failed,
    status: ended ? null : statusMark(report.statuses),
    ended,
    activity: report.activity,
    sizedElsewhere: report.sizedElsewhere === true && ended === null,
    agent: server === null && ended === null && runsAgent(report, facts, context.profiles),
  };
}

/** What a tab, or the window, is called after a pane: its name, and its last folder. */
export function paneLabel(description: PaneDescription): string {
  if (description.where === "") return description.name;
  const folder = lastFolder(description.where);
  return folder === description.name ? folder : `${description.name} · ${folder}`;
}

/** Whether two programs are the same one, as pictures and names compare them. */
export function sameProgram(a: string, b: string): boolean {
  return programKey(a) === programKey(b);
}
