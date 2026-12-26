import { Activity, Download, ListChecks, MessagesSquare, ServerCog, Settings } from "lucide-react";
import { useRemoteWorkspace } from "../lib/remote-workspace";

type Section = "conversations" | "local-export" | "server-config" | "settings" | "archive-health" | "tasks";

interface NavigationProps {
  active: Section;
  onSelect: (section: Section) => void;
}

const items: Array<{ id: Section; label: string; icon: typeof MessagesSquare }> = [
  { id: "local-export", label: "本机", icon: Download },
  { id: "conversations", label: "会话", icon: MessagesSquare },
  { id: "server-config", label: "采集端", icon: ServerCog },
  { id: "archive-health", label: "归档健康", icon: Activity },
  { id: "tasks", label: "任务中心", icon: ListChecks },
];

export function Navigation({ active, onSelect }: NavigationProps) {
  const remote = useRemoteWorkspace();
  return (
    <nav className="primary-nav" aria-label="主导航">
      {items.filter(({ id }) => !remote || id !== "local-export").map(({ id, label, icon: Icon }) => (
        <button
          className={active === id ? "nav-item active" : "nav-item"}
          key={id}
          aria-label={label}
          title={label}
          onClick={() => onSelect(id)}
          type="button"
        >
          <Icon size={19} strokeWidth={1.9} />
          <span>{label}</span>
        </button>
      ))}
      <div className="nav-spacer" />
      <button
        className={active === "settings" ? "nav-item nav-settings active" : "nav-item nav-settings"}
        aria-label="设置"
        title="设置"
        onClick={() => onSelect("settings")}
        type="button"
      >
        <Settings size={19} strokeWidth={1.9} />
        <span>设置</span>
      </button>
    </nav>
  );
}
