// Writes down how the hosts stand whenever that changes, puts its panel where it is told
// and keeps that in its setting, and asks for a server to be connected to again.
const said = (hosts) =>
  lume.log.info(
    `hosts ${hosts.map((host) => `${host.label}=${host.state}${host.reason === undefined ? "" : " why"}`).join(", ")}`,
  );
lume.hosts.list().then(said);
lume.hosts.onChange(said);

void lume.panels.set("side", [{ id: "one", label: "One" }]);

lume.commands.register("place", async (args) => {
  await lume.settings.set("side", args.area);
  await lume.commands.execute("lume.panel.place", {
    panel: `${lume.self.id}.side`,
    area: args.area,
  });
  lume.log.info(`placed ${args.area}`);
});

lume.commands.register("connect", async (args) => {
  try {
    await lume.hosts.connect(args.host);
    lume.log.info(`connect ${args.host}: begun`);
  } catch (error) {
    lume.log.info(`connect ${args.host}: ${error.code}`);
  }
});
