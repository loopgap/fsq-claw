import type { LucideIcon } from "lucide-react";
import {
  Activity,
  Bug,
  Database,
  FolderTree,
  Layers,
  ListChecks,
  MessageSquare,
  Settings,
  Users,
  Wrench,
} from "lucide-react";
import type { PanelId } from "@/store/appStore";
import type { TranslationKey } from "@/i18n";
import type { ProductGlyphName } from "@/components/ProductGlyph";

export interface NavigationItem {
  id: PanelId;
  icon: LucideIcon;
  label: string;
  labelKey: TranslationKey;
  shortcut: string;
  glyph: ProductGlyphName;
}

export interface NavigationSection {
  label: string;
  labelKey: TranslationKey;
  items: readonly NavigationItem[];
}

export const NAV_SECTIONS: readonly NavigationSection[] = [
  {
    label: "Workspace",
    labelKey: "nav.workspace",
    items: [
      { id: "chat", icon: MessageSquare, glyph: "chat", label: "Chat", labelKey: "nav.chat", shortcut: "Ctrl/⌘1" },
      { id: "run-center", icon: ListChecks, glyph: "run-center", label: "Run Center", labelKey: "nav.runCenter", shortcut: "Ctrl/⌘2" },
      { id: "agents", icon: Users, glyph: "agents", label: "Agents", labelKey: "nav.agents", shortcut: "Ctrl/⌘3" },
      { id: "context", icon: Layers, glyph: "context", label: "Context", labelKey: "nav.context", shortcut: "Ctrl/⌘4" },
      { id: "worktree", icon: FolderTree, glyph: "worktree", label: "Worktree", labelKey: "nav.worktree", shortcut: "Ctrl/⌘5" },
    ],
  },
  {
    label: "Operations",
    labelKey: "nav.operations",
    items: [
      { id: "process", icon: Activity, glyph: "process", label: "Process", labelKey: "nav.process", shortcut: "Ctrl/⌘6" },
      { id: "memory", icon: Database, glyph: "memory", label: "Memory", labelKey: "nav.memory", shortcut: "Ctrl/⌘7" },
      { id: "tools", icon: Wrench, glyph: "tools", label: "Tools", labelKey: "nav.tools", shortcut: "Ctrl/⌘8" },
      { id: "debug", icon: Bug, glyph: "debug", label: "Debug", labelKey: "nav.debug", shortcut: "Ctrl/⌘9" },
    ],
  },
  {
    label: "System",
    labelKey: "nav.system",
      items: [{ id: "settings", icon: Settings, glyph: "settings", label: "Settings", labelKey: "nav.settings", shortcut: "Ctrl/⌘0" }],
  },
];

// Keep a flat, stable keyboard order for shortcuts and active-route lookup.
export const NAV_ITEMS: readonly NavigationItem[] = NAV_SECTIONS.flatMap(({ items }) => items);
