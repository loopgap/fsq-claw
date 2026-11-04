import { useEffect } from "react";
import { useAppStore } from "@/store/appStore";
import { NAV_ITEMS } from "@/navigation";

/**
 * Global keyboard shortcuts for the GUI
 */
export function useKeyboard() {
  const setActivePanel = useAppStore((state) => state.setActivePanel);
  const toggleSidebar = useAppStore((state) => state.toggleSidebar);
  const toggleDarkMode = useAppStore((state) => state.toggleDarkMode);
  const setMobileNavOpen = useAppStore((state) => state.setMobileNavOpen);
  const mobileNavOpen = useAppStore((state) => state.mobileNavOpen);

  useEffect(() => {
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape" && mobileNavOpen) {
        e.preventDefault();
        setMobileNavOpen(false);
        return;
      }

      const target = e.target as HTMLElement | null;
      const isEditing = target?.isContentEditable
        || target?.tagName === "INPUT"
        || target?.tagName === "TEXTAREA"
        || target?.tagName === "SELECT";
      if (isEditing) return;

      if (e.metaKey || e.ctrlKey) {
        const shortcutIndex = e.key === "0" ? 9 : Number(e.key) - 1;
        const panel = Number.isInteger(shortcutIndex) && shortcutIndex >= 0
          ? NAV_ITEMS[shortcutIndex]
          : undefined;
        if (panel) {
          e.preventDefault();
          setActivePanel(panel.id);
          return;
        }

        switch (e.key) {
          case "b":
            e.preventDefault();
            toggleSidebar();
            break;
          case "d":
            e.preventDefault();
            toggleDarkMode();
            break;
        }
      }
    };

    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [mobileNavOpen, setActivePanel, setMobileNavOpen, toggleSidebar, toggleDarkMode]);
}
