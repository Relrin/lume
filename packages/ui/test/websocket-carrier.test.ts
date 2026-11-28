import { afterEach, describe, expect, it, vi } from "vitest";

import type { Carrier, CarrierOpened } from "../src/transport/carrier.ts";
import {
  AppCarrier,
  WebSocketCarrier,
  type WebSocketTicket,
} from "../src/transport/websocket-carrier.ts";

const TICKET: WebSocketTicket = {
  url: "ws://127.0.0.1:5000/",
  protocol: "lume.carrier.v1",
  ticket: "ticket.00ff",
};

const WIRE_OPENED = {
  carrier: 3,
  limits: {
    max_payload: 65536,
    max_control_message: 1048576,
    max_hydrate: 4194304,
    credit_window: 524288,
  },
  default_backend: "local",
};

const OPENED: CarrierOpened = {
  carrier: 3,
  limits: { maxPayload: 65536, maxControlMessage: 1048576, maxHydrate: 4194304 },
  creditWindow: 524288,
  defaultBackend: "local",
};

/** A socket with a test at the other end instead of the core. */
class FakeSocket {
  binaryType = "blob";
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onclose: ((event: { code: number }) => void) | null = null;
  readonly sent: Uint8Array[] = [];
  closed = false;

  constructor(
    readonly url: string,
    readonly protocols: string[],
  ) {}

  send(frames: Uint8Array): void {
    this.sent.push(frames);
  }

  close(): void {
    this.closed = true;
  }

  /** The core says something. */
  says(data: unknown): void {
    this.onmessage?.({ data });
  }

  /** The core closes the socket. */
  ends(code: number): void {
    this.onclose?.({ code });
  }
}

function carrier(): { carrier: WebSocketCarrier; socket: () => FakeSocket } {
  let made: FakeSocket | undefined;
  const carrier = new WebSocketCarrier(
    TICKET,
    (url, protocols) => {
      made = new FakeSocket(url, protocols);
      return made as unknown as WebSocket;
    },
    50,
  );
  return { carrier, socket: () => made! };
}

/** A carrier that stands for the channel. */
function channel(): Carrier & { opened: number } {
  return {
    opened: 0,
    open() {
      this.opened += 1;
      return Promise.resolve(OPENED);
    },
    send: () => Promise.resolve(),
    command: () => Promise.reject(new Error("no commands here")),
  };
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe("the WebSocket carrier", () => {
  it("offers its ticket as a subprotocol and opens with what the core says first", async () => {
    const { carrier: ws, socket } = carrier();
    const received: number[][] = [];
    const opening = ws.open((frames) => received.push([...frames]));
    expect(socket().url).toBe(TICKET.url);
    expect(socket().protocols).toEqual([TICKET.protocol, TICKET.ticket]);
    expect(socket().binaryType).toBe("arraybuffer");

    socket().says(JSON.stringify(WIRE_OPENED));
    await expect(opening).resolves.toEqual(OPENED);

    socket().says(new Uint8Array([1, 2, 3]).buffer);
    expect(received).toEqual([[1, 2, 3]]);

    await ws.send(new Uint8Array([9]));
    expect(socket().sent).toEqual([new Uint8Array([9])]);
  });

  it("does not open when the first message is not what opening says", async () => {
    const { carrier: ws, socket } = carrier();
    const opening = ws.open(() => undefined);
    socket().says(new Uint8Array([1]).buffer);
    await expect(opening).rejects.toThrow();
    expect(socket().closed).toBe(true);
  });

  it("gives up when the socket does not open in time", async () => {
    const { carrier: ws, socket } = carrier();
    await expect(ws.open(() => undefined)).rejects.toThrow(/in time/);
    expect(socket().closed).toBe(true);
  });

  it("refuses frames once the core has replaced the carrier, as the channel would", async () => {
    const { carrier: ws, socket } = carrier();
    const opening = ws.open(() => undefined);
    socket().says(JSON.stringify(WIRE_OPENED));
    await opening;
    socket().ends(4000);
    await expect(ws.send(new Uint8Array([1]))).rejects.toMatchObject({ code: "stale_carrier" });
  });

  it("refuses frames once the socket has closed otherwise", async () => {
    const { carrier: ws, socket } = carrier();
    const opening = ws.open(() => undefined);
    socket().says(JSON.stringify(WIRE_OPENED));
    await opening;
    socket().ends(1006);
    await expect(ws.send(new Uint8Array([1]))).rejects.toMatchObject({ code: "no_carrier" });
  });
});

describe("the page's carrier", () => {
  it("uses the WebSocket when the core hands out a ticket and it opens", async () => {
    const fallback = channel();
    const { carrier: ws, socket } = carrier();
    const app = new AppCarrier(
      () => Promise.resolve(TICKET),
      () => ws,
      () => fallback,
    );
    const opening = app.open(() => undefined);
    await vi.waitFor(() => expect(socket()).toBeDefined());
    socket().says(JSON.stringify(WIRE_OPENED));
    await expect(opening).resolves.toEqual(OPENED);
    expect(app.kind).toBe("websocket");
    expect(fallback.opened).toBe(0);
  });

  it("uses the channel when the core hands out no ticket", async () => {
    const fallback = channel();
    const socketMade = vi.fn();
    const app = new AppCarrier(
      () => Promise.resolve(null),
      socketMade,
      () => fallback,
    );
    await expect(app.open(() => undefined)).resolves.toEqual(OPENED);
    expect(app.kind).toBe("channel");
    expect(socketMade).not.toHaveBeenCalled();
  });

  it("uses the channel when the socket does not open", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => undefined);
    const fallback = channel();
    const { carrier: ws } = carrier();
    const app = new AppCarrier(
      () => Promise.resolve(TICKET),
      () => ws,
      () => fallback,
    );
    await expect(app.open(() => undefined)).resolves.toEqual(OPENED);
    expect(app.kind).toBe("channel");
    expect(fallback.opened).toBe(1);
  });

  it("uses the channel when asking for a ticket fails", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => undefined);
    const fallback = channel();
    const app = new AppCarrier(
      () => Promise.reject(new Error("refused")),
      () => carrier().carrier,
      () => fallback,
    );
    await expect(app.open(() => undefined)).resolves.toEqual(OPENED);
    expect(app.kind).toBe("channel");
  });
});
