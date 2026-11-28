// Counts its announcements, and tells whoever listens of each one.
let count = 0;
lume.services.export("count", () => ({ count }));
lume.commands.register("announce", async () => {
  count++;
  await lume.services.notify("changed", { count });
  // An event its manifest does not declare is refused.
  try {
    await lume.services.notify("undeclared", null);
    lume.log.info("undeclared was sent");
  } catch (error) {
    lume.log.info(`undeclared refused: ${error.code}`);
  }
});
