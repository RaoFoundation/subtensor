import type { TempLogger } from "./file-log.js";

/**
 * Run a script's main function and exit as soon as it settles. Polkadot.js keeps
 * timers for up to five seconds after disconnecting; they would only delay the exit.
 */
export function runMain(main: () => Promise<void>, logger: TempLogger): void {
  main().then(
    async () => {
      await logger.flush();
      process.exit(0);
    },
    async (error) => {
      await logger.error(error);
      await logger.flush();
      process.exit(1);
    }
  );
}
