import { existsSync } from "node:fs";
import { join } from "node:path";

const expectedRoutes = [
  "index.html",
  "agent-operator-guide/index.html",
  "agent-registry/index.html",
  "cloudflare-deploy/index.html",
  "concepts-glossary/index.html",
  "first-swarm/index.html",
  "key-storage/index.html",
  "mcp/index.html",
  "q1-release-evidence/index.html",
  "q2-release-evidence/index.html",
  "q3-release-evidence/index.html",
  "q3-release-notes/index.html",
  "q4-roadmap/index.html",
  "quarter-roadmap/index.html",
  "registry-durability/index.html",
  "release-checklist/index.html",
  "roadmap/index.html",
  "schema-versions/index.html",
  "supply-chain/index.html",
  "troubleshooting/index.html",
  "usage/index.html",
];

const dist = new URL("../dist/", import.meta.url).pathname;
const missing = expectedRoutes.filter((route) => !existsSync(join(dist, route)));

if (missing.length > 0) {
  console.error("Starlight build is missing expected route(s):");
  for (const route of missing) {
    console.error(`- ${route}`);
  }
  process.exit(1);
}

console.log(`Verified ${expectedRoutes.length} Starlight route(s).`);
