// Writes down each event it hears, then what the workspaces, the hosts and the pane
// with the keyboard are.
lume.services.onEvent("test.announcer", "changed", (data) => {
  lume.log.info(`heard changed ${data.count}`);
});
lume.workspace.onListChange((workspaces) => {
  const open = workspaces.filter((workspace) => workspace.open).map((workspace) => workspace.name);
  const current = workspaces.find((workspace) => workspace.current)?.name ?? "none";
  lume.log.info(`workspaces open ${open.join(",")} current ${current}`);
});
lume.hosts
  .list()
  .then((hosts) => lume.log.info(`hosts ${hosts.map((host) => host.kind).join(",")}`));
lume.sessions
  .list()
  .then((sessions) =>
    lume.log.info(`sessions in ${sessions.map((session) => session.workspace ?? "-").join(",")}`),
  );
lume.panes.focused().then((focused) => lume.log.info(`focused in ${focused?.workspace ?? "none"}`));
lume.panes.onFocus((focused) => lume.log.info(`focus moved to ${focused?.workspace ?? "none"}`));
