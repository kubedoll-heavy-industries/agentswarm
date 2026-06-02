import { defineConfig } from "astro/config";
import starlight from "@astrojs/starlight";

export default defineConfig({
  site: "https://agentswarm.pages.dev",
  output: "static",
  integrations: [
    starlight({
      title: "AgentSwarm",
      social: [
        {
          icon: "github",
          label: "GitHub",
          href: "https://github.com/Kubedoll-Heavy-Industries/agentswarm",
        },
      ],
      sidebar: [
        {
          label: "Getting Started",
          items: [
            { link: "/", label: "Overview" },
            { link: "/first-swarm/", label: "First swarm" },
            { link: "/usage/", label: "Usage guide" },
            { link: "/concepts-glossary/", label: "Concepts glossary" },
            { link: "/key-storage/", label: "Key storage" },
          ],
        },
        {
          label: "Operating",
          items: [
            { link: "/agent-operator-guide/", label: "Agent operator guide" },
            { link: "/mcp/", label: "MCP entrypoint" },
            { link: "/agent-registry/", label: "Agent registry" },
            { link: "/registry-durability/", label: "Registry durability" },
            { link: "/troubleshooting/", label: "Troubleshooting" },
            { link: "/cloudflare-deploy/", label: "Cloudflare deployment" },
          ],
        },
        {
          label: "Release & Policy",
          items: [
            { link: "/release-checklist/", label: "Release checklist" },
            { link: "/schema-versions/", label: "Schema versions" },
            { link: "/supply-chain/", label: "Supply-chain guardrails" },
            { link: "/q1-release-evidence/", label: "Q1 release evidence" },
            { link: "/q2-release-evidence/", label: "Q2 release evidence" },
            { link: "/q3-release-evidence/", label: "Q3 release evidence" },
            { link: "/q3-release-notes/", label: "Q3 release notes" },
          ],
        },
        {
          label: "Planning",
          items: [
            { link: "/roadmap/", label: "Roadmap snapshot" },
            { link: "/quarter-roadmap/", label: "Q3 roadmap archive" },
            { link: "/q4-roadmap/", label: "Q4 roadmap" },
          ],
        },
      ],
      lastUpdated: false,
    }),
  ],
});
