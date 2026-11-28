/**
 * A carrier over a WebSocket on the loopback address, which the core offers when its
 * settings ask for one.
 *
 * The frames are the channel's frames, under the same credit; only what carries them
 * differs. Frames to the core leave on the socket without waiting for an answer, and
 * frames from it arrive without passing through the webview's own messaging.
 *
 * Getting in takes a ticket, which only this page can get: it comes from a command, and
 * every command carries the page's token. The ticket is good for one connection, so it
 * is kept nowhere but here, and offered as a subprotocol so that it never appears in an
 * address. The core's first message says what opening the carrier says; every later one
 * is frames.
 */

import { type Carrier, type CarrierOpened, openedFromWire, TauriCarrier } from "./carrier.ts";
import { invoke, type CommandName } from "./invoke.ts";

/** What the core hands out for connecting. */
export interface WebSocketTicket {
  readonly url: string;
  /** The subprotocol the core speaks. */
  readonly protocol: string;
  /** The ticket itself, as the subprotocol that carries it. */
  readonly ticket: string;
}

/** How long the socket may take to open and say what the carrier is. */
export const WEBSOCKET_OPEN_TIMEOUT_MS = 1000;

/** The close code the core uses for a carrier that a newer one has replaced. */
const CLOSE_STALE = 4000;

/** Makes a socket. Tests hand in one of their own. */
export type SocketMaker = (url: string, protocols: string[]) => WebSocket;

const makeSocket: SocketMaker = (url, protocols) => new WebSocket(url, protocols);

/** Why the carrier cannot be used any more, in the shape a refused command has. */
interface Lost {
  readonly code: string;
  readonly message: string;
}

export class WebSocketCarrier implements Carrier {
  readonly #ticket: WebSocketTicket;
  readonly #make: SocketMaker;
  readonly #timeoutMs: number;
  #socket: WebSocket | undefined;
  #lost: Lost | undefined;

  constructor(
    ticket: WebSocketTicket,
    make: SocketMaker = makeSocket,
    timeoutMs = WEBSOCKET_OPEN_TIMEOUT_MS,
  ) {
    this.#ticket = ticket;
    this.#make = make;
    this.#timeoutMs = timeoutMs;
  }

  open(receive: (frames: Uint8Array) => void): Promise<CarrierOpened> {
    return new Promise((resolve, reject) => {
      const socket = this.#make(this.#ticket.url, [this.#ticket.protocol, this.#ticket.ticket]);
      socket.binaryType = "arraybuffer";
      this.#socket = socket;
      let opened = false;
      const timer = setTimeout(() => {
        if (opened) return;
        this.#lost = { code: "no_carrier", message: "the carrier's socket did not open in time" };
        socket.close();
        reject(new Error(this.#lost.message));
      }, this.#timeoutMs);
      socket.onmessage = (event: MessageEvent<unknown>) => {
        if (opened) {
          if (event.data instanceof ArrayBuffer) receive(new Uint8Array(event.data));
          return;
        }
        clearTimeout(timer);
        if (typeof event.data !== "string") {
          socket.close();
          reject(new Error("the carrier's socket did not start with what opening it says"));
          return;
        }
        try {
          resolve(openedFromWire(JSON.parse(event.data)));
          opened = true;
        } catch (error) {
          socket.close();
          reject(error instanceof Error ? error : new Error(String(error)));
        }
      };
      socket.onclose = (event: CloseEvent) => {
        this.#lost ??=
          event.code === CLOSE_STALE
            ? { code: "stale_carrier", message: "the carrier has been replaced" }
            : { code: "no_carrier", message: "the carrier's socket has closed" };
        if (!opened) {
          clearTimeout(timer);
          reject(new Error(this.#lost.message));
        }
      };
    });
  }

  send(frames: Uint8Array): Promise<void> {
    if (this.#lost) return Promise.reject(this.#lost);
    if (!this.#socket) return Promise.reject(new Error("the carrier is not open"));
    // The page's frames are never in shared memory.
    this.#socket.send(frames as Uint8Array<ArrayBuffer>);
    return Promise.resolve();
  }

  command<T>(name: CommandName, args: Record<string, unknown> = {}): Promise<T> {
    return invoke<T>(name, args);
  }
}

/** Asks the core for a ticket; `null` when frames are to travel on the channel. */
type TicketSource = () => Promise<WebSocketTicket | null>;

const askForTicket: TicketSource = () => invoke<WebSocketTicket | null>("carrier_ws_ticket");

/**
 * The page's carrier: a WebSocket when the core offers one and it opens, the webview's
 * channel otherwise. Which it is is settled when it opens.
 */
export class AppCarrier implements Carrier {
  readonly #ticket: TicketSource;
  readonly #socket: (ticket: WebSocketTicket) => Carrier;
  readonly #channel: () => Carrier;
  #chosen: Carrier | undefined;
  #kind: "websocket" | "channel" | undefined;

  constructor(
    ticket: TicketSource = askForTicket,
    socket: (ticket: WebSocketTicket) => Carrier = (ticket) => new WebSocketCarrier(ticket),
    channel: () => Carrier = () => new TauriCarrier(),
  ) {
    this.#ticket = ticket;
    this.#socket = socket;
    this.#channel = channel;
  }

  /** What carries the frames, once open. */
  get kind(): "websocket" | "channel" | undefined {
    return this.#kind;
  }

  async open(receive: (frames: Uint8Array) => void): Promise<CarrierOpened> {
    let ticket: WebSocketTicket | null = null;
    try {
      ticket = await this.#ticket();
    } catch (error) {
      console.warn("no ticket for the WebSocket carrier; using the channel", error);
    }
    if (ticket) {
      const socket = this.#socket(ticket);
      try {
        const opened = await socket.open(receive);
        this.#chosen = socket;
        this.#kind = "websocket";
        return opened;
      } catch (error) {
        console.warn("the WebSocket carrier did not open; using the channel", error);
      }
    }
    const channel = this.#channel();
    const opened = await channel.open(receive);
    this.#chosen = channel;
    this.#kind = "channel";
    return opened;
  }

  send(frames: Uint8Array): Promise<void> {
    if (!this.#chosen) return Promise.reject(new Error("the carrier is not open"));
    return this.#chosen.send(frames);
  }

  command<T>(name: CommandName, args: Record<string, unknown> = {}): Promise<T> {
    // Commands go the same way whatever carries the frames.
    return invoke<T>(name, args);
  }
}
