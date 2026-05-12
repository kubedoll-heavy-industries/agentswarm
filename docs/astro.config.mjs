import { defineConfig } from "astro/config";
import starlight from "@astrojs/starlight";

export default defineConfig({
  integrations: [
    starlight({
      title: "AgentSwarm",
      social: {
        github: "https://github.com/Kubedoll-Heavy-Industries/agentswarm",
      },
      sidebar: [
        {
          label: "Getting Started",
          items: [
            { slug: "index", label: "Overview" },
            { slug: "usage", label: "Usage guide" },
            { slug: "key-storage", label: "Key storage" },
          ],
        },
        {
          label: "Operations",
          items: [
            { slug: "mcp", label: "MCP entrypoint" },
            { slug: "agent-registry", label: "Agent registry" },
            { slug: "roadmap", label: "Roadmap snapshot" },
          ],
        },
      ],
      lastUpdated: false,
    }),
  ],
});
