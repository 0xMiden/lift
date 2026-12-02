import { once } from "node:events";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

// Each split desk reads its own configuration when the Next modules load.
const frontends = new URL("../../frontends/", import.meta.url);
const require = createRequire(new URL("package.json", frontends));
const app = require("next")({ dev: false, dir: fileURLToPath(new URL("apps/credit/", frontends)) });
process.once("disconnect", () => process.exit(0));
await app.prepare();
const server = createServer(app.getRequestHandler());
server.listen(0, "127.0.0.1");
await once(server, "listening");
process.send(`http://127.0.0.1:${server.address().port}`);
