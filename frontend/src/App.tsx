import { RestrictToVerticalAxis } from "@dnd-kit/abstract/modifiers";
import {
KeyboardSensor,
PointerActivationConstraints,
PointerSensor,
} from "@dnd-kit/dom";
import {
DragDropProvider,
DragOverlay,
type DragEndEvent,
} from "@dnd-kit/react";
import { isSortable,useSortable } from "@dnd-kit/react/sortable";
import type { SvgIconComponent } from "@mui/icons-material";
import ArrowRight from "@mui/icons-material/ArrowForwardOutlined";
import ChevronLeftOutlined from "@mui/icons-material/ChevronLeftOutlined";
import ChevronRightOutlined from "@mui/icons-material/ChevronRightOutlined";
import X from "@mui/icons-material/CloseOutlined";
import DarkModeOutlined from "@mui/icons-material/DarkModeOutlined";
import Server from "@mui/icons-material/DnsOutlined";
import GripVertical from "@mui/icons-material/DragIndicatorOutlined";
import ListFilter from "@mui/icons-material/FilterListOutlined";
import Fingerprint from "@mui/icons-material/FingerprintOutlined";
import Activity from "@mui/icons-material/InsightsOutlined";
import KeyRound from "@mui/icons-material/KeyOutlined";
import LightModeOutlined from "@mui/icons-material/LightModeOutlined";
import LogOut from "@mui/icons-material/LogoutOutlined";
import Menu from "@mui/icons-material/MenuOutlined";
import Bell from "@mui/icons-material/NotificationsOutlined";
import RefreshCw from "@mui/icons-material/RefreshOutlined";
import Settings from "@mui/icons-material/SettingsOutlined";
import Boxes from "@mui/icons-material/ViewInArOutlined";
import EyeOff from "@mui/icons-material/VisibilityOffOutlined";
import Eye from "@mui/icons-material/VisibilityOutlined";
import ListItemButton from "@mui/material/ListItemButton";
import { useColorScheme } from "@mui/material/styles";
import {
createContext,
lazy,
Suspense,
useCallback,
useContext,
useEffect,
useMemo,
useRef,
useState,
type ReactNode,
} from "react";
import {
createBrowserRouter,
Link,
Navigate,
Route,
RouterProvider,
Routes,
useLocation,
} from "react-router";

import { ApiKeysPage } from "@/components/ApiKeysPage";
import { CliAuthPage } from "@/components/CliAuthPage";
import { LocaleSwitch } from "@/components/LocaleSwitch";
import { OverviewSkeleton } from "@/components/console/OverviewSkeleton";
import { FaroLogo } from "@/components/console/FaroLogo";
import { LogsPage } from "@/components/LogsPage";
import { ModelsPage } from "@/components/ModelsPage";
import { NotificationsPage } from "@/components/NotificationsPage";
import { OAuthPage } from "@/components/OAuthPage";
import { ProvidersPage } from "@/components/ProvidersPage";
import { SettingsPage } from "@/components/SettingsPage";
import {
ApiRequestError,
loadApiKeyWorkspace,
loadProviderWorkspace,
loadRuntimeSettings,
loadSystemConfig,
previewRuntimeEnv,
subscribeAuthenticationFailures,
updateProvider,
} from "@/lib/api";
import { formatVersionLabel } from "@/lib/format";
import { t,useI18n } from "@/lib/i18n";
import type {
ApiKeyWorkspace,
ConnectionSettings,
ProviderGroup,
ProviderWorkspace,
RuntimeEnvPreviewResponse,
RuntimeSettingsResponse,
SystemConfigResponse,
} from "@/lib/types";
import Alert from "@mui/material/Alert";
import Box from "@mui/material/Box";
import Button from "@mui/material/Button";
import Card from "@mui/material/Card";
import CardContent from "@mui/material/CardContent";
import CircularProgress from "@mui/material/CircularProgress";
import Collapse from "@mui/material/Collapse";
import Drawer from "@mui/material/Drawer";
import IconButton from "@mui/material/IconButton";
import InputAdornment from "@mui/material/InputAdornment";
import Snackbar from "@mui/material/Snackbar";
import TextField from "@mui/material/TextField";
import Tooltip from "@mui/material/Tooltip";
import Typography from "@mui/material/Typography";
import useMediaQuery from "@mui/material/useMediaQuery";
const OverviewPage = lazy(() => import("@/components/OverviewPage"));
const PharosPrototypePage =
  process.env.NODE_ENV === "production"
    ? null
    : lazy(() => import("@/prototype/PharosPrototypePage"));
const brandWordmarkSx = {
  color: "var(--mui-palette-primary-main)",
} as const;
const SIDEBAR_COLLAPSED_KEY = "faro_sidebar_collapsed";
function readSidebarCollapsed(): boolean {
  if (typeof window === "undefined") return false;
  return window.localStorage.getItem(SIDEBAR_COLLAPSED_KEY) === "1";
}
const PageHeaderSlotContext = createContext<HTMLDivElement | null>(null);
export function usePageHeaderSlot(): HTMLDivElement | null {
  return useContext(PageHeaderSlotContext);
}
type LoadState = "idle" | "loading" | "ready";
type ConsoleMode = "connect" | "checking" | "console" | "error";
type ConnectionIssue = "apiBase" | "adminToken" | "general" | null;
interface ConnectionFailure {
  issue: Exclude<ConnectionIssue, null>;
  message: string;
}
export interface AppDataContext {
  settings: ConnectionSettings;
  providers: ProviderWorkspace[];
  providersLoaded: boolean;
  providerGroups: ProviderGroup[];
  apiKeys: ApiKeyWorkspace[];
  systemConfig: SystemConfigResponse | null;
  runtimeSettings: RuntimeSettingsResponse | null;
  runtimeEnvPreview: RuntimeEnvPreviewResponse | null;
  status: LoadState;
  /** 最近一次后台请求是否成功——顶栏连接指示器据此渲染，不能靠硬编码。 */
  linkOk: boolean;
  message: string;
  refreshKey: number;
  loadProviders: (successMessage?: string) => Promise<void>;
  updateProviderEnabled: (id: number, enabled: boolean) => Promise<void>;
  loadApiKeys: (successMessage?: string) => Promise<void>;
  loadSettings: (successMessage?: string) => Promise<void>;
  onApiBaseChange: (value: string) => void;
  onAdminTokenChange: (value: string) => void;
  onRefresh: (successMessage?: string) => Promise<void>;
  onLogout: () => void;
  onMessage: (message: string) => void;
}
const API_BASE_KEY = "faro_api_base";
const LEGACY_API_BASE_KEY = "little_gate_api_base";
const ADMIN_TOKEN_KEY = "faro_admin_token";
const LEGACY_ADMIN_TOKEN_KEY = "little_gate_admin_token";
const NAV_ORDER_KEY = "faro_nav_order";
const LEGACY_NAV_ORDER_KEY = "little_gate_nav_order";
const NAV_ITEMS_BY_KEY = {
  overview: {
    to: "/overview",
    label: "总览",
    icon: Activity,
  },
  upstreams: {
    to: "/upstreams",
    label: "上游",
    icon: Server,
  },
  oauth: {
    to: "/oauth",
    label: "OAuth 登录",
    icon: Fingerprint,
  },
  models: {
    to: "/models",
    label: "模型",
    icon: Boxes,
  },
  logs: {
    to: "/logs",
    label: "日志",
    icon: ListFilter,
  },
  keys: {
    to: "/keys",
    label: "访问密钥",
    icon: KeyRound,
  },
  notifications: {
    to: "/notifications",
    label: "通知",
    icon: Bell,
  },
  settings: {
    to: "/settings",
    label: "设置",
    icon: Settings,
  },
} as const;
type NavKey = keyof typeof NAV_ITEMS_BY_KEY;
const DEFAULT_NAV_ORDER: NavKey[] = [
  "overview",
  "upstreams",
  "oauth",
  "models",
  "logs",
  "keys",
  "notifications",
  "settings",
];
const NAVIGATION_SORTABLE_TYPE = "primary-navigation";
const NAVIGATION_SORT_INSTRUCTIONS_ID = "primary-nav-sort-instructions";
const NAVIGATION_SORT_TRANSITION = {
  duration: 120,
  easing: "cubic-bezier(0.22, 1, 0.36, 1)",
  idle: true,
};
const NAVIGATION_DROP_ANIMATION = {
  duration: 110,
  easing: "cubic-bezier(0.22, 1, 0.36, 1)",
};
const NAVIGATION_DRAG_SENSORS = [
  PointerSensor.configure({
    activationConstraints(event) {
      if (event.pointerType === "touch") {
        return [
          new PointerActivationConstraints.Delay({
            value: 180,
            tolerance: 8,
          }),
        ];
      }
      return [
        new PointerActivationConstraints.Distance({
          value: 3,
        }),
      ];
    },
  }),
  KeyboardSensor.configure({
    keyboardCodes: {
      start: ["Space"],
      cancel: ["Escape"],
      end: ["Space", "Enter", "Tab"],
      up: ["ArrowUp"],
      down: ["ArrowDown"],
      left: ["ArrowLeft"],
      right: ["ArrowRight"],
    },
    offset: {
      x: 0,
      y: 52,
    },
  }),
];
const NAVIGATION_DRAG_MODIFIERS = [RestrictToVerticalAxis];
interface NavigationItemView {
  key: NavKey;
  to: string;
  label: string;
  icon: SvgIconComponent;
}
function defaultApiBase() {
  if (typeof window === "undefined") return "http://127.0.0.1:18080";
  return window.location.origin;
}
function readSettings(): ConnectionSettings {
  if (typeof window === "undefined") {
    return {
      apiBase: defaultApiBase(),
      adminToken: "",
    };
  }
  return {
    apiBase:
      window.localStorage.getItem(API_BASE_KEY) ??
      window.localStorage.getItem(LEGACY_API_BASE_KEY) ??
      defaultApiBase(),
    adminToken:
      window.sessionStorage.getItem(ADMIN_TOKEN_KEY) ??
      window.sessionStorage.getItem(LEGACY_ADMIN_TOKEN_KEY) ??
      "",
  };
}
function persistSettings(settings: ConnectionSettings) {
  if (typeof window === "undefined") return;
  window.localStorage.setItem(API_BASE_KEY, settings.apiBase);
  window.sessionStorage.setItem(ADMIN_TOKEN_KEY, settings.adminToken);
  if (!settings.adminToken) {
    window.sessionStorage.removeItem(LEGACY_ADMIN_TOKEN_KEY);
  }
}
function describeConnectionFailure(error: unknown): ConnectionFailure {
  if (error instanceof ApiRequestError) {
    if (error.status === 401 || error.status === 403) {
      return {
        issue: "adminToken",
        message: t("管理员口令不正确，请重新输入。"),
      };
    }
    if (error.status === 404) {
      return {
        issue: "apiBase",
        message: t("未找到管理接口，请检查服务地址。"),
      };
    }
    if (error.status >= 500) {
      return {
        issue: "general",
        message: t("服务暂时不可用，请稍后重试。"),
      };
    }
  }
  if (error instanceof TypeError) {
    return {
      issue: "apiBase",
      message: t("无法连接服务，请检查服务地址和网络后重试。"),
    };
  }
  return {
    issue: "general",
    message: t("登录失败，请检查服务地址后重试。"),
  };
}
function isNavKey(value: string): value is NavKey {
  return value in NAV_ITEMS_BY_KEY;
}
function normalizeNavOrder(values: string[]): NavKey[] {
  const ordered: NavKey[] = [];
  for (const value of values) {
    if (isNavKey(value) && !ordered.includes(value)) {
      ordered.push(value);
    }
  }
  if (!ordered.includes("models")) {
    const upstreamIndex = ordered.indexOf("upstreams");
    const logsIndex = ordered.indexOf("logs");
    const insertAt =
      upstreamIndex >= 0
        ? upstreamIndex + 1
        : logsIndex >= 0
          ? logsIndex
          : ordered.length;
    ordered.splice(insertAt, 0, "models");
  }
  if (!ordered.includes("oauth")) {
    const upstreamIndex = ordered.indexOf("upstreams");
    const modelsIndex = ordered.indexOf("models");
    const insertAt =
      upstreamIndex >= 0
        ? upstreamIndex + 1
        : modelsIndex >= 0
          ? modelsIndex
          : ordered.length;
    ordered.splice(insertAt, 0, "oauth");
  }
  for (const value of DEFAULT_NAV_ORDER) {
    if (!ordered.includes(value)) {
      ordered.push(value);
    }
  }
  return ordered;
}
function readNavOrder(): NavKey[] {
  if (typeof window === "undefined") return DEFAULT_NAV_ORDER;
  const raw =
    window.localStorage.getItem(NAV_ORDER_KEY) ??
    window.localStorage.getItem(LEGACY_NAV_ORDER_KEY);
  if (!raw) return DEFAULT_NAV_ORDER;
  try {
    const parsed = JSON.parse(raw);
    if (Array.isArray(parsed)) {
      return normalizeNavOrder(
        parsed.filter((item): item is string => typeof item === "string"),
      );
    }
  } catch {
    return DEFAULT_NAV_ORDER;
  }
  return DEFAULT_NAV_ORDER;
}
function persistNavOrder(order: NavKey[]) {
  if (typeof window === "undefined") return;
  window.localStorage.setItem(NAV_ORDER_KEY, JSON.stringify(order));
}
function moveNavKey(order: NavKey[], from: NavKey, toIndex: number): NavKey[] {
  const next = [...order];
  const fromIndex = next.indexOf(from);
  const boundedIndex = Math.max(0, Math.min(toIndex, next.length - 1));
  if (fromIndex < 0 || fromIndex === boundedIndex) return order;
  const [item] = next.splice(fromIndex, 1);
  next.splice(boundedIndex, 0, item);
  return next;
}
function NavigationItemContent(props: {
  item: NavigationItemView;
  active: boolean;
  collapsed?: boolean;
  overlay?: boolean;
}) {
  const { t } = useI18n();
  const Icon = props.item.icon;
  return (
    <>
      <Box
        sx={{
          display: "flex",
          width: 18,
          height: 18,
          flexShrink: 0,
          alignItems: "center",
          justifyContent: "center",
          color: props.overlay
            ? "var(--mui-palette-primary-main)"
            : props.active
              ? "var(--mui-palette-primary-contrastText)"
              : "var(--mui-palette-text-secondary)",
          transition: "color 120ms ease",
          "& .MuiSvgIcon-root": { fontSize: 17 },
        }}
        aria-hidden="true"
        component="span"
      >
        <Icon fontSize="small" />
      </Box>
      <Box
        sx={
          props.collapsed
            ? {
                position: "absolute",
                width: "1px",
                height: "1px",
                padding: 0,
                margin: "-1px",
                overflow: "hidden",
                clipPath: "inset(50%)",
                whiteSpace: "nowrap",
                borderWidth: 0,
              }
            : {
                minWidth: 0,
                flex: 1,
                overflow: "hidden",
                textOverflow: "ellipsis",
                whiteSpace: "nowrap",
                lineHeight: 1.3,
              }
        }
        component="span"
      >
        {t(props.item.label)}
      </Box>
      {!props.collapsed ? (
        <Box
          data-nav-grip="true"
          sx={{
            display: "flex",
            alignItems: "center",
            color: props.overlay
              ? "var(--mui-palette-primary-main)"
              : props.active
                ? "var(--mui-palette-primary-contrastText)"
                : "var(--mui-palette-text-secondary)",
            opacity: props.overlay ? 1 : 0,
            transition: "opacity 120ms ease",
            "& .MuiSvgIcon-root": { fontSize: 14 },
          }}
          aria-hidden="true"
          component="span"
        >
          <GripVertical fontSize="small" />
        </Box>
      ) : null}
    </>
  );
}
function SortableNavigationItem(props: {
  item: NavigationItemView;
  index: number;
  active: boolean;
  collapsed?: boolean;
  reducedMotion: boolean;
  onNavigate?: () => void;
}) {
  const { t } = useI18n();
  const { ref, isDragSource, isDropTarget, isDropping } = useSortable({
    id: props.item.key,
    index: props.index,
    group: NAVIGATION_SORTABLE_TYPE,
    type: NAVIGATION_SORTABLE_TYPE,
    accept: NAVIGATION_SORTABLE_TYPE,
    transition: props.reducedMotion ? null : NAVIGATION_SORT_TRANSITION,
  });
  const button = (
    <ListItemButton
      selected={props.active}
      disableRipple
      disableTouchRipple
      style={{
        flexGrow: 0,
        touchAction: "none",
        willChange: isDragSource ? "transform" : undefined,
      }}
      ref={ref}
      component={Link}
      to={props.item.to}
      onClick={props.onNavigate}
      aria-current={props.active ? "page" : undefined}
      aria-describedby={NAVIGATION_SORT_INSTRUCTIONS_ID}
      aria-keyshortcuts="Space ArrowUp ArrowDown"
      data-nav-key={props.item.key}
      data-nav-sortable="true"
      data-nav-dragging={isDragSource ? "true" : undefined}
      data-nav-drop-target={isDropTarget ? "true" : undefined}
      sx={[
        {
          position: "relative",
          display: "flex",
          minHeight: 36,
          width: "100%",
          cursor: "pointer",
          WebkitUserSelect: "none",
          userSelect: "none",
          alignItems: "center",
          justifyContent: props.collapsed ? "center" : "flex-start",
          gap: 1.25,
          borderRadius: "6px",
          borderStyle: "solid",
          borderWidth: "1px",
          px: props.collapsed ? 0 : 1.375,
          py: 0.5,
          mb: 0.25,
          fontSize: "0.825rem",
          fontWeight: 400,
          outlineStyle: "none",
          transitionProperty: "background-color,border-color,color",
          transitionTimingFunction: "cubic-bezier(0, 0, 0.2, 1)",
          transitionDuration: "100ms",
          "@media (pointer: coarse)": { minHeight: 40 },
          "&:active": { cursor: "grabbing" },
          "&:hover [data-nav-grip='true'], &:focus-visible [data-nav-grip='true'], &[data-nav-dragging='true'] [data-nav-grip='true']":
            { opacity: 0.6 },
          "@media (prefers-reduced-motion: reduce)": {
            transitionProperty: "none",
          },
          ...(isDragSource
            ? {
                borderColor:
                  "color-mix(in oklab, var(--mui-palette-primary-main) 45%, transparent)",
                backgroundColor:
                  "color-mix(in oklab, var(--mui-palette-primary-main) 10%, transparent)",
                color: "var(--mui-palette-primary-main)",
                opacity: 0.32,
              }
            : isDropTarget
              ? {
                  borderColor:
                    "color-mix(in oklab, var(--mui-palette-primary-main) 45%, transparent)",
                  backgroundColor:
                    "color-mix(in oklab, var(--mui-palette-primary-main) 10%, transparent)",
                  color: "var(--mui-palette-primary-main)",
                }
              : props.active
                ? {
                    borderColor: "transparent",
                    backgroundColor: "var(--mui-palette-primary-main)",
                    "&.Mui-selected": {
                      backgroundColor: "var(--mui-palette-primary-main)",
                    },
                    "&.Mui-selected:hover": {
                      backgroundColor: "var(--mui-palette-primary-dark)",
                    },
                    fontWeight: 600,
                    color: "var(--mui-palette-primary-contrastText)",
                  }
                : {
                    borderColor: "transparent",
                    color: "var(--mui-palette-text-primary)",
                    "&:hover": {
                      "@media (hover: hover)": {
                        backgroundColor: "var(--mui-palette-action-hover)",
                        color: "var(--mui-palette-text-primary)",
                        "& .MuiSvgIcon-root": {
                          color: "var(--mui-palette-text-primary)",
                        },
                      },
                    },
                  }),
          ...(isDropping ? { pointerEvents: "none" } : {}),
        },
        {
          WebkitTapHighlightColor: "transparent",
          "&:focus-visible": {
            outline: "2px solid var(--mui-palette-primary-main)",
            outlineOffset: "-2px",
          },
        },
      ]}
    >
      <NavigationItemContent
        item={props.item}
        active={props.active}
        collapsed={props.collapsed}
      />
    </ListItemButton>
  );
  return props.collapsed ? (
    <Tooltip title={t(props.item.label)} placement="right">
      {button}
    </Tooltip>
  ) : (
    button
  );
}
function NavigationDragPreview(props: {
  item: NavigationItemView;
  index: number;
  active: boolean;
}) {
  return (
    <Box
      aria-hidden="true"
      sx={[
        {
          display: "flex",
          minHeight: 32,
          width: "100%",
          alignItems: "center",
          gap: 1,
          borderRadius: "6px",
          borderStyle: "solid",
          borderWidth: "1px",
          borderColor:
            "color-mix(in oklab, var(--mui-palette-primary-main) 45%, transparent)",
          backgroundColor: "var(--mui-palette-background-paper)",
          px: 1,
          py: 0.5,
          fontSize: "0.8125rem",
          fontWeight: 600,
          color: "var(--mui-palette-primary-main)",
        },
        {
          boxShadow:
            "0 10px 24px -16px rgb(0 0 0 / 0.35), 0 4px 10px -8px rgb(0 0 0 / 0.2)",
          transform: "scale(1.015)",
        },
      ]}
    >
      <NavigationItemContent item={props.item} active={props.active} overlay />
    </Box>
  );
}
function TopShell(props: { data: AppDataContext; children: ReactNode }) {
  const { t } = useI18n();
  const location = useLocation();
  const [navigationOpen, setNavigationOpen] = useState(false);
  const [sidebarCollapsed, setSidebarCollapsed] = useState(readSidebarCollapsed);
  const [headerSlot, setHeaderSlot] = useState<HTMLDivElement | null>(null);
  const { mode, systemMode, setMode } = useColorScheme();
  const resolvedMode = (mode === "system" ? systemMode : mode) ?? "light";
  const statusLabel =
    props.data.status === "loading"
      ? t("刷新中")
      : props.data.linkOk
        ? t("已连接")
        : t("连接异常");
  const statusDotColor =
    props.data.status === "loading"
      ? "warning.main"
      : props.data.linkOk
        ? "success.main"
        : "error.main";
  const compact = useMediaQuery("(max-width: 1199.95px)", { noSsr: true });
  const closeNavigation = () => setNavigationOpen(false);
  const toggleSidebarCollapsed = () => {
    setSidebarCollapsed((current) => {
      const next = !current;
      if (typeof window !== "undefined") {
        window.localStorage.setItem(SIDEBAR_COLLAPSED_KEY, next ? "1" : "0");
      }
      return next;
    });
  };
  const [navOrder, setNavOrder] = useState<NavKey[]>(readNavOrder);
  const reducedMotion = useMediaQuery("(prefers-reduced-motion: reduce)", {
    noSsr: true,
  });
  const navItems = useMemo<NavigationItemView[]>(
    () =>
      [
        ...navOrder.filter(
          (key) => key !== "notifications" && key !== "settings",
        ),
        ...navOrder.filter(
          (key) => key === "notifications" || key === "settings",
        ),
      ].map((key) => ({
        key,
        ...NAV_ITEMS_BY_KEY[key],
      })),
    [navOrder],
  );
  const currentItem =
    location.pathname === "/cli-auth"
      ? { to: "/cli-auth", label: "CLI 设备授权", icon: KeyRound }
      : (navItems.find((item) => location.pathname.startsWith(item.to)) ??
        NAV_ITEMS_BY_KEY.overview);
  const serviceVersion = formatVersionLabel(
    props.data.systemConfig?.build?.version,
  );
  const serviceCommitTitle = (() => {
    const commit = props.data.systemConfig?.build?.commit?.trim();
    return commit && commit !== "unknown" ? commit : undefined;
  })();
  const reorderNav = useCallback((event: DragEndEvent) => {
    if (event.canceled) return;
    const source = event.operation.source;
    if (!isSortable(source)) return;
    const sourceKey = String(source.id);
    if (!isNavKey(sourceKey)) return;
    const targetIndex = source.index;
    if (source.initialIndex === targetIndex) return;
    setNavOrder((current) => {
      const grouped = [
        ...current.filter(
          (key) => key !== "notifications" && key !== "settings",
        ),
        ...current.filter(
          (key) => key === "notifications" || key === "settings",
        ),
      ];
      const sameSection = (key: NavKey) =>
        (key === "notifications" || key === "settings") ===
        (sourceKey === "notifications" || sourceKey === "settings");
      if (!grouped[targetIndex] || !sameSection(grouped[targetIndex]))
        return current;
      const next = moveNavKey(grouped, sourceKey, targetIndex);
      if (next === current) return current;
      persistNavOrder(next);
      return next;
    });
  }, []);

  const collapsedDesktop = !compact && sidebarCollapsed;
  const sidebar = (
    <Box
      sx={{
        display: "flex",
        height: "100%",
        width: compact ? "100%" : collapsedDesktop ? 58 : 196,
        flexShrink: 0,
        flexDirection: "column",
        pt: compact ? 2 : 2.25,
        pb: 1.25,
        px: collapsedDesktop ? 1 : 1.5,
        backgroundColor:
          "color-mix(in srgb, var(--mui-palette-text-primary) 2.2%, var(--mui-palette-background-default))",
        borderRight: compact ? 0 : "1px solid var(--mui-palette-divider)",
        transition: reducedMotion ? "none" : "width 160ms ease",
      }}
      component="aside"
    >
      {compact ? (
        <Box
          sx={{
            mb: 2,
            display: "flex",
            alignItems: "center",
            justifyContent: "space-between",
            gap: 1,
            px: 0.75,
            minHeight: 32,
          }}
        >
          <Box
            component={Link}
            to="/overview"
            onClick={closeNavigation}
            sx={{
              display: "flex",
              minWidth: 0,
              alignItems: "center",
              gap: 1,
            }}
          >
            <FaroLogo size={20} />
            <Box
              sx={{
                display: "inline-block",
                fontSize: "0.875rem",
                lineHeight: 1.2,
                fontWeight: 700,
                letterSpacing: "0.04em",
                ...brandWordmarkSx,
              }}
              component="span"
            >
              FARO
            </Box>
          </Box>
          <IconButton aria-label={t("关闭导航")} onClick={closeNavigation}>
            <X fontSize="small" />
          </IconButton>
        </Box>
      ) : null}
      <DragDropProvider
        sensors={NAVIGATION_DRAG_SENSORS}
        modifiers={NAVIGATION_DRAG_MODIFIERS}
        onDragEnd={reorderNav}
      >
        <Box
          sx={{
            display: "flex",
            minHeight: 0,
            flex: 1,
            flexDirection: "column",
            overflowY: "auto",
          }}
          aria-label="Primary"
          component="nav"
        >
          <Box
            id={NAVIGATION_SORT_INSTRUCTIONS_ID}
            sx={{
              position: "absolute",
              width: "1px",
              height: "1px",
              padding: "0",
              margin: "-1px",
              overflow: "hidden",
              clipPath: "inset(50%)",
              whiteSpace: "nowrap",
              borderWidth: "0",
            }}
          >
            {t(
              "拖动任意导航项可调整顺序。键盘操作：按空格开始，使用上下方向键移动，再按空格完成。",
            )}
          </Box>
          {!collapsedDesktop ? (
            <Box
              sx={{
                px: 1.25,
                pb: 0.75,
                fontSize: "0.72rem",
                lineHeight: 1.4,
                fontWeight: 500,
                color: "var(--mui-palette-text-secondary)",
              }}
            >
              {t("工作空间")}
            </Box>
          ) : null}
          {navItems.slice(0, 6).map((item, index) => (
            <SortableNavigationItem
              key={item.key}
              item={item}
              index={index}
              active={location.pathname.startsWith(item.to)}
              collapsed={collapsedDesktop}
              reducedMotion={reducedMotion}
              onNavigate={closeNavigation}
            />
          ))}
          <Box sx={{ height: collapsedDesktop ? 12 : 20, flexShrink: 0 }} />
          {!collapsedDesktop ? (
            <Box
              sx={{
                px: 1.25,
                pb: 0.75,
                fontSize: "0.72rem",
                lineHeight: 1.4,
                fontWeight: 500,
                color: "var(--mui-palette-text-secondary)",
              }}
            >
              {t("管理")}
            </Box>
          ) : null}
          {navItems.slice(6).map((item, index) => (
            <SortableNavigationItem
              key={item.key}
              item={item}
              index={index + 6}
              active={location.pathname.startsWith(item.to)}
              collapsed={collapsedDesktop}
              reducedMotion={reducedMotion}
              onNavigate={closeNavigation}
            />
          ))}
        </Box>
        <DragOverlay
          style={{ pointerEvents: "none", zIndex: 1500 }}
          dropAnimation={reducedMotion ? null : NAVIGATION_DROP_ANIMATION}
        >
          {(source) => {
            const key = String(source.id);
            if (!isNavKey(key)) return null;
            const item = navItems.find((candidate) => candidate.key === key);
            return item ? (
              <NavigationDragPreview
                item={item}
                index={navOrder.indexOf(key)}
                active={location.pathname.startsWith(item.to)}
              />
            ) : null;
          }}
        </DragOverlay>
      </DragDropProvider>
      <Box
        sx={{
          mt: 1.25,
          display: "flex",
          flexDirection: "column",
          gap: 0.75,
          borderTop: "1px solid var(--mui-palette-divider)",
          pt: 1.25,
        }}
      >
        {!props.data.linkOk && !collapsedDesktop ? (
          <Typography
            role="status"
            variant="caption"
            color="error"
            title={props.data.message}
            sx={{
              px: 0.75,
              overflowWrap: "anywhere",
              display: "-webkit-box",
              WebkitBoxOrient: "vertical",
              WebkitLineClamp: 2,
              overflow: "hidden",
            }}
          >
            {props.data.message}
          </Typography>
        ) : null}
        {!compact ? (
          <Button
            type="button"
            size="small"
            variant="text"
            fullWidth
            aria-label={t(collapsedDesktop ? "展开菜单" : "收起菜单")}
            onClick={toggleSidebarCollapsed}
            sx={{
              justifyContent: collapsedDesktop ? "center" : "flex-start",
              minWidth: 0,
              minHeight: 32,
              px: collapsedDesktop ? 0 : 1.25,
              borderRadius: "6px",
              gap: 1,
              fontSize: "0.78rem",
              fontWeight: 400,
              color: "var(--mui-palette-text-secondary)",
              "&:hover": {
                backgroundColor: "var(--mui-palette-action-hover)",
                color: "var(--mui-palette-text-primary)",
              },
            }}
          >
            {collapsedDesktop ? (
              <ChevronRightOutlined fontSize="small" />
            ) : (
              <>
                <ChevronLeftOutlined fontSize="small" />
                <Box component="span">{t("收起菜单")}</Box>
              </>
            )}
          </Button>
        ) : null}
      </Box>
    </Box>
  );

  return (
    <Box
      sx={{
        display: "flex",
        flexDirection: "column",
        minHeight: "100dvh",
        height: { lg: "100dvh" },
        overflow: { lg: "hidden" },
        backgroundColor: "var(--mui-palette-background-default)",
      }}
    >
      <Box
        component="a"
        href="#main-content"
        sx={{
          position: "fixed",
          left: "1rem",
          top: "1rem",
          zIndex: "1500",
          transform: "translateY(-150%)",
          borderRadius: "6px",
          backgroundColor: "var(--mui-palette-primary-main)",
          paddingInline: "1rem",
          paddingBlock: "0.625rem",
          color: "var(--mui-palette-primary-contrastText)",
          "&:focus": { transform: "translateY(0)" },
        }}
      >
        {t("跳转到内容")}
      </Box>

      {/* Quiet 46px Pharos Top Utility Bar */}
      <Box
        component="header"
        sx={{
          position: { xs: "sticky", lg: "static" },
          top: 0,
          zIndex: 1100,
          height: 46,
          flexShrink: 0,
          px: { xs: 1.75, lg: 2.5 },
          backgroundColor: "var(--mui-palette-background-paper)",
          borderBottom: "1px solid var(--mui-palette-divider)",
          display: "flex",
          alignItems: "center",
          justifyContent: "space-between",
          gap: 2,
        }}
      >
        <Box sx={{ display: "flex", alignItems: "center", gap: 1 }}>
          {compact ? (
            <IconButton
              aria-label={t("打开导航")}
              aria-expanded={navigationOpen}
              aria-controls={navigationOpen ? "mobile-navigation" : undefined}
              onClick={() => setNavigationOpen(true)}
            >
              <Menu fontSize="small" />
            </IconButton>
          ) : null}
          <Box
            component={Link}
            to="/overview"
            onClick={closeNavigation}
            sx={{
              display: "inline-flex",
              alignItems: "center",
              gap: 1.1,
            }}
          >
            <FaroLogo size={20} />
            <Box
              component="span"
              sx={{
                fontSize: "0.875rem",
                lineHeight: 1.2,
                fontWeight: 700,
                letterSpacing: "0.04em",
                ...brandWordmarkSx,
              }}
            >
              FARO
            </Box>
          </Box>
        </Box>

        <Box sx={{ display: "flex", alignItems: "center", gap: 0.75 }}>
          <Tooltip
            title={
              `${props.data.settings.apiBase} · ${statusLabel}` +
              (serviceCommitTitle ? ` · ${serviceCommitTitle}` : "")
            }
          >
            <Box
              sx={{
                display: "inline-flex",
                alignItems: "center",
                gap: 0.75,
                mr: 0.5,
                cursor: "default",
              }}
            >
              <Box
                component="span"
                role="status"
                aria-label={statusLabel}
                sx={{
                  width: 6,
                  height: 6,
                  borderRadius: "50%",
                  flexShrink: 0,
                  bgcolor: statusDotColor,
                }}
              />
              <Box
                component="span"
                sx={{
                  fontSize: "0.75rem",
                  color: "var(--mui-palette-text-secondary)",
                  fontFamily:
                    'ui-monospace, "Cascadia Code", SFMono-Regular, Consolas, monospace',
                  fontVariantNumeric: "tabular-nums",
                }}
              >
                {serviceVersion}
              </Box>
            </Box>
          </Tooltip>

          <Tooltip
            title={t(
              resolvedMode === "dark" ? "切换浅色模式" : "切换深色模式",
            )}
          >
            <IconButton
              type="button"
              size="small"
              aria-label={t(
                resolvedMode === "dark" ? "切换浅色模式" : "切换深色模式",
              )}
              onClick={() =>
                setMode(resolvedMode === "dark" ? "light" : "dark")
              }
              sx={{
                width: 30,
                height: 30,
                color: "var(--mui-palette-text-secondary)",
                "& .MuiSvgIcon-root": { fontSize: 16 },
                "&:hover": {
                  backgroundColor: "var(--mui-palette-action-hover)",
                  color: "var(--mui-palette-text-primary)",
                },
              }}
            >
              {resolvedMode === "dark" ? (
                <LightModeOutlined fontSize="small" />
              ) : (
                <DarkModeOutlined fontSize="small" />
              )}
            </IconButton>
          </Tooltip>

          <Tooltip title={t("刷新控制台数据")}>
            <IconButton
              type="button"
              size="small"
              aria-label={t("刷新控制台数据")}
              disabled={props.data.status === "loading"}
              onClick={() => void props.data.onRefresh()}
              sx={{
                width: 30,
                height: 30,
                color: "var(--mui-palette-text-secondary)",
                "& .MuiSvgIcon-root": { fontSize: 16 },
                "&:hover": {
                  backgroundColor: "var(--mui-palette-action-hover)",
                  color: "var(--mui-palette-text-primary)",
                },
              }}
            >
              <RefreshCw fontSize="small" />
            </IconButton>
          </Tooltip>

          <Tooltip title={t("退出")}>
            <IconButton
              type="button"
              size="small"
              aria-label={t("退出")}
              onClick={props.data.onLogout}
              sx={{
                width: 30,
                height: 30,
                color: "var(--mui-palette-text-secondary)",
                "& .MuiSvgIcon-root": { fontSize: 16 },
                "&:hover": {
                  backgroundColor: "var(--mui-palette-action-hover)",
                  color: "var(--mui-palette-text-primary)",
                },
              }}
            >
              <LogOut fontSize="small" />
            </IconButton>
          </Tooltip>
        </Box>
      </Box>

      {/* Body: Left Sidebar + Breathable Main Canvas */}
      <Box
        sx={{
          display: "flex",
          flex: 1,
          minHeight: 0,
          width: "100%",
        }}
      >
        {compact ? (
          <Drawer
            open={navigationOpen}
            onClose={closeNavigation}
            slotProps={{
              paper: {
                id: "mobile-navigation",
                role: "dialog",
                "aria-modal": true,
                "aria-label": t("主导航"),
                sx: {
                  width: 240,
                  maxWidth: "calc(100vw - 32px)",
                },
              },
            }}
          >
            {sidebar}
          </Drawer>
        ) : (
          sidebar
        )}

        <Box
          sx={{
            minWidth: 0,
            flex: 1,
            width: "100%",
            display: "flex",
            flexDirection: "column",
            minHeight: 0,
            overflowY: { lg: "auto" },
            px: { xs: 2.25, md: 3.5, xl: 4.5 },
            py: { xs: 2, md: 2.75 },
          }}
          component="main"
          id="main-content"
          tabIndex={-1}
        >
          <Box
            sx={{
              marginInline: "auto",
              display: "flex",
              width: "100%",
              maxWidth: "1440px",
              flex: 1,
              minHeight: 0,
              flexDirection: "column",
              gap: 2.25,
            }}
          >
            <Box
              sx={{
                flexShrink: 0,
                display: "flex",
                flexDirection: "column",
                gap: 1.5,
                "@media (width >= 48rem)": {
                  flexDirection: "row",
                  alignItems: "center",
                  justifyContent: "space-between",
                },
              }}
              component="header"
            >
              <Box sx={{ minWidth: "0" }}>
                <Typography component="h1" variant="h1" sx={{ lineHeight: 1.3 }}>
                  {t(currentItem.label)}
                </Typography>
              </Box>
              <Box
                ref={setHeaderSlot}
                sx={{
                  display: "flex",
                  alignItems: "center",
                  gap: 1,
                  flexWrap: "wrap",
                  "&:empty": { display: "none" },
                }}
              />
            </Box>
            <PageHeaderSlotContext.Provider value={headerSlot}>
              {props.children}
            </PageHeaderSlotContext.Provider>
          </Box>
        </Box>
      </Box>
    </Box>
  );
}
function ConnectionGate(props: {
  settings: ConnectionSettings;
  status: LoadState;
  message: string;
  issue: ConnectionIssue;
  onApiBaseChange: (value: string) => void;
  onAdminTokenChange: (value: string) => void;
  onRefresh: (successMessage?: string) => Promise<void>;
}) {
  const { t } = useI18n();
  const { mode, systemMode, setMode } = useColorScheme();
  const resolvedMode = (mode === "system" ? systemMode : mode) ?? "light";
  const apiBaseInputRef = useRef<HTMLInputElement>(null);
  const adminTokenInputRef = useRef<HTMLInputElement>(null);
  const [showToken, setShowToken] = useState(false);
  const [showApiBaseField, setShowApiBaseField] = useState(
    () => props.issue === "apiBase" || !props.settings.apiBase.trim(),
  );
  const connecting = props.status === "loading";
  const apiBaseLockedOpen =
    props.issue === "apiBase" || !props.settings.apiBase.trim();
  const showApiBase = showApiBaseField || apiBaseLockedOpen;
  const compactApiBase = props.settings.apiBase
    .trim()
    .replace(/^https?:\/\//, "")
    .replace(/\/+$/, "");

  useEffect(() => {
    if (props.issue === "apiBase") {
      setShowApiBaseField(true);
      apiBaseInputRef.current?.focus();
    }
    if (props.issue === "adminToken") adminTokenInputRef.current?.focus();
  }, [props.issue]);

  return (
    <Box
      sx={{
        display: "flex",
        minHeight: "100dvh",
        flexDirection: "column",
        bgcolor: "background.default",
      }}
    >
      <Box
        component="header"
        sx={{
          display: "flex",
          alignItems: "center",
          justifyContent: "flex-end",
          gap: 1,
          px: { xs: 2, sm: 3 },
          py: 2,
        }}
      >
        <Tooltip
          title={t(
            resolvedMode === "dark" ? "切换浅色模式" : "切换深色模式",
          )}
        >
          <IconButton
            aria-label={t(
              resolvedMode === "dark" ? "切换浅色模式" : "切换深色模式",
            )}
            onClick={() =>
              setMode(resolvedMode === "dark" ? "light" : "dark")
            }
            sx={{
              color: "text.secondary",
              "&:hover": { color: "text.primary" },
            }}
          >
            {resolvedMode === "dark" ? (
              <LightModeOutlined fontSize="small" />
            ) : (
              <DarkModeOutlined fontSize="small" />
            )}
          </IconButton>
        </Tooltip>
        <LocaleSwitch />
      </Box>
      <Box
        component="main"
        sx={{
          display: "flex",
          flex: 1,
          flexDirection: "column",
          alignItems: "center",
          justifyContent: "center",
          px: 2,
          pb: { xs: 6, sm: 9 },
        }}
      >
        <Box sx={{ width: "100%", maxWidth: 380 }}>
          <Card
            variant="outlined"
            sx={{
              width: "100%",
              bgcolor: "background.paper",
              boxShadow: "none",
            }}
          >
            <CardContent
              sx={{
                p: { xs: 2.75, sm: 3.5 },
                "&:last-child": { pb: { xs: 2.75, sm: 3.5 } },
              }}
            >
              <Box sx={{ display: "flex", alignItems: "center", gap: 1.25 }}>
                <FaroLogo size={24} />
                <Typography
                  component="h1"
                  sx={{
                    fontSize: "0.9375rem",
                    lineHeight: 1.2,
                    fontWeight: 700,
                    letterSpacing: "0.04em",
                    ...brandWordmarkSx,
                  }}
                >
                  FARO
                </Typography>
              </Box>
              <Typography
                variant="body2"
                sx={{ mt: 1, lineHeight: 1.5, color: "text.secondary" }}
              >
                {t("输入管理员口令以验证身份。")}
              </Typography>
              <Box
                sx={{
                  mt: 2.5,
                  display: "flex",
                  flexDirection: "column",
                }}
                aria-busy={connecting}
                component="form"
                onSubmit={(event) => {
                  event.preventDefault();
                  if (!connecting) void props.onRefresh();
                }}
              >
                <TextField
                  id="connection-admin-token"
                  type={showToken ? "text" : "password"}
                  value={props.settings.adminToken}
                  disabled={connecting}
                  error={props.issue === "adminToken"}
                  inputRef={adminTokenInputRef}
                  autoComplete="current-password"
                  autoFocus={props.issue !== "apiBase"}
                  onChange={(event) =>
                    props.onAdminTokenChange(event.target.value)
                  }
                  placeholder={t("输入管理员口令")}
                  label={t("管理员口令")}
                  slotProps={{
                    input: {
                      startAdornment: (
                        <InputAdornment position="start">
                          <KeyRound fontSize="small" />
                        </InputAdornment>
                      ),
                      endAdornment: (
                        <InputAdornment position="end">
                          <IconButton
                            type="button"
                            aria-label={t(
                              showToken ? "隐藏口令" : "显示口令",
                            )}
                            aria-pressed={showToken}
                            disabled={connecting}
                            onClick={() => setShowToken((value) => !value)}
                            edge="end"
                          >
                            {showToken ? (
                              <EyeOff fontSize="small" />
                            ) : (
                              <Eye fontSize="small" />
                            )}
                          </IconButton>
                        </InputAdornment>
                      ),
                    },
                    htmlInput: {
                      "aria-describedby": "connection-status-message",
                      "aria-invalid": props.issue === "adminToken",
                      autoCapitalize: "none",
                      spellCheck: false,
                    },
                  }}
                />
                <Collapse in={showApiBase} unmountOnExit>
                  <Box sx={{ pt: 2 }}>
                    <TextField
                      id="connection-api-base"
                      value={props.settings.apiBase}
                      disabled={connecting}
                      error={props.issue === "apiBase"}
                      inputRef={apiBaseInputRef}
                      autoComplete="url"
                      onChange={(event) => {
                        setShowApiBaseField(true);
                        props.onApiBaseChange(event.target.value);
                      }}
                      placeholder={t("http://127.0.0.1:8080")}
                      label={t("服务地址")}
                      slotProps={{
                        input: {
                          startAdornment: (
                            <InputAdornment position="start">
                              <Server fontSize="small" />
                            </InputAdornment>
                          ),
                        },
                        htmlInput: {
                          "aria-describedby": "connection-status-message",
                          "aria-invalid": props.issue === "apiBase",
                          autoCapitalize: "none",
                          spellCheck: false,
                        },
                      }}
                    />
                  </Box>
                </Collapse>
                {props.issue ? (
                  <Alert severity="error" role="alert" sx={{ mt: 2 }}>
                    <Box id="connection-status-message">{props.message}</Box>
                  </Alert>
                ) : null}
                <Button
                  loading={Boolean(connecting)}
                  type="submit"
                  fullWidth
                  disabled={connecting}
                  endIcon={
                    !connecting ? <ArrowRight fontSize="small" /> : undefined
                  }
                  sx={{ mt: 2, height: 38 }}
                >
                  {t(connecting ? "CONNECTING..." : "ENTER CONSOLE")}
                </Button>
              </Box>
            </CardContent>
          </Card>
          <Box
            sx={{
              mt: 1.5,
              display: "flex",
              alignItems: "center",
              justifyContent: "space-between",
              gap: 1.5,
              minHeight: 24,
            }}
          >
            {!props.issue ? (
              <Box
                id="connection-status-message"
                role="status"
                sx={{
                  display: "inline-flex",
                  alignItems: "center",
                  gap: 0.75,
                  minWidth: 0,
                  fontSize: "0.75rem",
                  color: "text.secondary",
                }}
              >
                <Box
                  component="span"
                  sx={{
                    width: 6,
                    height: 6,
                    flexShrink: 0,
                    borderRadius: "50%",
                    bgcolor: "text.disabled",
                  }}
                />
                <Box
                  component="span"
                  sx={{
                    overflow: "hidden",
                    textOverflow: "ellipsis",
                    whiteSpace: "nowrap",
                  }}
                >
                  {props.message}
                </Box>
              </Box>
            ) : null}
            {!apiBaseLockedOpen ? (
              <Tooltip
                title={
                  showApiBase
                    ? t("收起服务地址")
                    : `${t("修改服务地址")}: ${props.settings.apiBase}`
                }
              >
                <Button
                  type="button"
                  variant="text"
                  size="small"
                  disabled={connecting}
                  onClick={() => setShowApiBaseField((value) => !value)}
                  sx={{
                    ml: "auto",
                    mr: -0.75,
                    minHeight: 24,
                    minWidth: 0,
                    px: 0.75,
                    py: 0.25,
                    gap: 0.5,
                    fontSize: "0.75rem",
                    fontWeight: 400,
                    color: "text.secondary",
                    maxWidth: 220,
                    "&:hover": {
                      color: "text.primary",
                      bgcolor: "action.hover",
                    },
                  }}
                >
                  {showApiBase ? (
                    t("收起服务地址")
                  ) : (
                    <>
                      <Box
                        component="span"
                        sx={{
                          overflow: "hidden",
                          textOverflow: "ellipsis",
                          whiteSpace: "nowrap",
                          fontFamily:
                            "ui-monospace, SFMono-Regular, Consolas, monospace",
                        }}
                      >
                        {compactApiBase}
                      </Box>
                      <Box
                        component="span"
                        sx={{ color: "text.disabled", flexShrink: 0 }}
                      >
                        ·
                      </Box>
                      <Box component="span" sx={{ flexShrink: 0 }}>
                        {t("修改")}
                      </Box>
                    </>
                  )}
                </Button>
              </Tooltip>
            ) : null}
          </Box>
        </Box>
      </Box>
    </Box>
  );
}
function UpstreamsPage(props: { data: AppDataContext }) {
  useEffect(() => {
    if (!props.data.providersLoaded) void props.data.loadProviders();
  }, [props.data.loadProviders]);
  return (
    <Box sx={{ display: "flex", flexDirection: "column", gap: "1rem" }}>
      <ProvidersPage
        loading={!props.data.providersLoaded}
        settings={props.data.settings}
        items={props.data.providers}
        onRefresh={props.data.loadProviders}
        onMessage={props.data.onMessage}
        onToggleEnabled={props.data.updateProviderEnabled}
      />
    </Box>
  );
}
function OAuthRoutePage(props: { data: AppDataContext }) {
  useEffect(() => {
    void props.data.loadProviders();
  }, [props.data.loadProviders]);
  return (
    <OAuthPage
      settings={props.data.settings}
      items={props.data.providers}
      loading={props.data.status === "loading"}
      onRefresh={props.data.loadProviders}
      onMessage={props.data.onMessage}
    />
  );
}
function KeysRoutePage(props: { data: AppDataContext }) {
  useEffect(() => {
    void props.data.loadApiKeys();
  }, [props.data.loadApiKeys]);
  return (
    <ApiKeysPage
      settings={props.data.settings}
      items={props.data.apiKeys}
      providers={props.data.providers}
      onRefresh={props.data.loadApiKeys}
      onMessage={props.data.onMessage}
    />
  );
}
function CliAuthRoutePage(props: { data: AppDataContext }) {
  useEffect(() => {
    if (props.data.providers.length === 0) {
      void props.data.loadProviders();
    }
  }, [props.data.loadProviders, props.data.providers.length]);
  return (
    <CliAuthPage
      settings={props.data.settings}
      providers={props.data.providers}
      onRefresh={props.data.loadApiKeys}
      onMessage={props.data.onMessage}
    />
  );
}
function LogsRoutePage(props: { data: AppDataContext }) {
  useEffect(() => {
    if (props.data.providers.length === 0) {
      void props.data.loadProviders();
    }
    if (props.data.apiKeys.length === 0) {
      void props.data.loadApiKeys();
    }
  }, [
    props.data.apiKeys.length,
    props.data.loadApiKeys,
    props.data.loadProviders,
    props.data.providers.length,
  ]);
  return (
    <LogsPage
      settings={props.data.settings}
      providers={props.data.providers}
      apiKeys={props.data.apiKeys}
      refreshKey={props.data.refreshKey}
      onMessage={props.data.onMessage}
    />
  );
}
function ModelsRoutePage({ data }: { data: AppDataContext }) {
  useEffect(() => {
    if (!data.providersLoaded) void data.loadProviders();
  }, [data.loadProviders]);
  return (
    <ModelsPage
      settings={data.settings}
      providers={data.providers}
      refreshKey={data.refreshKey}
      onMessage={data.onMessage}
    />
  );
}
function SettingsRoutePage({ data }: { data: AppDataContext }) {
  useEffect(() => {
    void data.loadSettings();
  }, [data.loadSettings]);
  return (
    <SettingsPage
      settings={data.settings}
      systemConfig={data.systemConfig}
      runtimeSettings={data.runtimeSettings}
      runtimeEnvPreview={data.runtimeEnvPreview}
      onApiBaseChange={data.onApiBaseChange}
      onAdminTokenChange={data.onAdminTokenChange}
      onRefresh={data.loadSettings}
      onMessage={data.onMessage}
    />
  );
}
function NotificationsRoutePage(props: { data: AppDataContext }) {
  useEffect(() => {
    const tasks: Promise<void>[] = [];
    if (props.data.providers.length === 0)
      tasks.push(props.data.loadProviders());
    if (props.data.apiKeys.length === 0) tasks.push(props.data.loadApiKeys());
    if (tasks.length > 0) void Promise.all(tasks);
  }, [
    props.data.apiKeys.length,
    props.data.loadApiKeys,
    props.data.loadProviders,
    props.data.providers.length,
  ]);
  return (
    <NotificationsPage
      settings={props.data.settings}
      providers={props.data.providers}
      apiKeys={props.data.apiKeys}
      onMessage={props.data.onMessage}
    />
  );
}
function ConsoleRoot() {
  const { t } = useI18n();
  const [settings, setSettings] = useState<ConnectionSettings>(readSettings);
  const [providers, setProviders] = useState<ProviderWorkspace[]>([]);
  const [providersLoaded, setProvidersLoaded] = useState(false);
  const [providerGroups, setProviderGroups] = useState<ProviderGroup[]>([]);
  const [apiKeys, setApiKeys] = useState<ApiKeyWorkspace[]>([]);
  const [systemConfig, setSystemConfig] = useState<SystemConfigResponse | null>(
    null,
  );
  const [runtimeSettings, setRuntimeSettings] =
    useState<RuntimeSettingsResponse | null>(null);
  const [runtimeEnvPreview, setRuntimeEnvPreview] =
    useState<RuntimeEnvPreviewResponse | null>(null);
  const [status, setStatus] = useState<LoadState>("idle");
  const [linkOk, setLinkOk] = useState(true);
  const [message, setMessage] = useState(t("未连接后台。"));
  const [notice, setNotice] = useState<{ message: string; key: number } | null>(
    null,
  );
  const [refreshKey, setRefreshKey] = useState(0);
  const [consoleMode, setConsoleMode] = useState<ConsoleMode>(() =>
    settings.adminToken.trim() ? "checking" : "connect",
  );
  const [connectionIssue, setConnectionIssue] = useState<ConnectionIssue>(null);
  const workspaceVersion = useRef(0);
  const providersRequestVersion = useRef(0);
  const authVersion = useRef(0);
  const authenticationRequest = useRef<{
    settings: ConnectionSettings;
    promise: Promise<SystemConfigResponse>;
  } | null>(null);
  const clearWorkspace = useCallback(() => {
    workspaceVersion.current += 1;
    setProviders([]);
    setProvidersLoaded(false);
    setProviderGroups([]);
    setApiKeys([]);
    setSystemConfig(null);
    setRuntimeSettings(null);
    setRuntimeEnvPreview(null);
  }, []);
  const loadProviders = useCallback(
    async (successMessage?: string) => {
      const current = settings;
      const generation = workspaceVersion.current;
      if (!current.adminToken.trim()) {
        setProviders([]);
        return;
      }
      const request = ++providersRequestVersion.current;
      const isCurrent = () =>
        generation === workspaceVersion.current && request === providersRequestVersion.current;
      setStatus("loading");
      setProvidersLoaded(false);
      try {
        const providerWorkspace = await loadProviderWorkspace(current);
        if (!isCurrent()) return;
        setProviders(providerWorkspace);
        setProviderGroups([]);
        setLinkOk(true);
        if (successMessage) setMessage(t(successMessage));
      } catch (error) {
        if (!isCurrent()) return;
        setProviders([]);
        setProviderGroups([]);
        setLinkOk(false);
        setMessage(error instanceof Error ? error.message : "读取上游失败。");
      } finally {
        if (isCurrent()) {
          setStatus("ready");
          setProvidersLoaded(true);
        }
      }
    },
    [settings],
  );
  const updateProviderEnabled = useCallback(
    async (id: number, enabled: boolean) => {
      const generation = workspaceVersion.current;
      await updateProvider(settings, id, { enabled });
      if (generation !== workspaceVersion.current) return;
      setProviders((current) =>
        current.map((item) =>
          item.provider.id === id ? { ...item, provider: { ...item.provider, enabled } } : item,
        ),
      );
      void loadProviders();
    },
    [settings, loadProviders],
  );
  const loadApiKeys = useCallback(
    async (successMessage?: string) => {
      const current = settings;
      const generation = workspaceVersion.current;
      if (!current.adminToken.trim()) {
        setApiKeys([]);
        return;
      }
      const request = ++providersRequestVersion.current;
      setStatus("loading");
      try {
        const [apiKeyWorkspace, providerWorkspace] = await Promise.all([
          loadApiKeyWorkspace(current),
          loadProviderWorkspace(current),
        ]);
        if (generation !== workspaceVersion.current) return;
        if (request === providersRequestVersion.current) {
          setProviders(providerWorkspace);
          setProvidersLoaded(true);
        }
        setApiKeys(apiKeyWorkspace);
        setProviderGroups([]);
        setLinkOk(true);
        if (successMessage) setMessage(t(successMessage));
      } catch (error) {
        if (generation !== workspaceVersion.current) return;
        setApiKeys([]);
        setProviderGroups([]);
        setLinkOk(false);
        setMessage(error instanceof Error ? error.message : "读取密钥失败。");
      } finally {
        if (generation === workspaceVersion.current) setStatus("ready");
      }
    },
    [settings],
  );
  const loadSettings = useCallback(
    async (successMessage?: string) => {
      const current = settings;
      const generation = workspaceVersion.current;
      if (!current.adminToken.trim()) {
        setSystemConfig(null);
        setRuntimeSettings(null);
        setRuntimeEnvPreview(null);
        return;
      }
      setStatus("loading");
      try {
        const [config, runtime, envPreview] = await Promise.all([
          loadSystemConfig(current),
          loadRuntimeSettings(current),
          previewRuntimeEnv(current),
        ]);
        if (generation !== workspaceVersion.current) return;
        setSystemConfig(config);
        setRuntimeSettings(runtime);
        setRuntimeEnvPreview(envPreview);
        setLinkOk(true);
        if (successMessage) setMessage(t(successMessage));
      } catch (error) {
        if (generation !== workspaceVersion.current) return;
        setSystemConfig(null);
        setRuntimeSettings(null);
        setRuntimeEnvPreview(null);
        setLinkOk(false);
        setMessage(error instanceof Error ? error.message : "读取设置失败。");
      } finally {
        if (generation === workspaceVersion.current) setStatus("ready");
      }
    },
    [settings],
  );
  const refreshData = useCallback(
    async (successMessage?: string) => {
      const current = settings;
      const generation = ++authVersion.current;
      if (consoleMode === "error") setConsoleMode("checking");
      persistSettings(current);
      setStatus("loading");
      if (!current.adminToken.trim()) {
        clearWorkspace();
        setMessage(t("请输入管理员口令。"));
        setConnectionIssue("adminToken");
        setConsoleMode("connect");
        setRefreshKey((value) => value + 1);
        setStatus("ready");
        return;
      }
      setConnectionIssue(null);
      setMessage(t("正在验证管理员口令…"));
      const request =
        authenticationRequest.current?.settings === current
          ? authenticationRequest.current
          : { settings: current, promise: loadSystemConfig(current) };
      authenticationRequest.current = request;
      try {
        const config = await request.promise;
        if (generation !== authVersion.current) return;
        setSystemConfig(config);
        setRefreshKey((value) => value + 1);
        setMessage(successMessage ? t(successMessage) : t("已连接。"));
        setConnectionIssue(null);
        setLinkOk(true);
        setConsoleMode("console");
      } catch (error) {
        if (generation !== authVersion.current) return;
        clearWorkspace();
        const failure = describeConnectionFailure(error);
        setMessage(failure.message);
        setConnectionIssue(failure.issue);
        setLinkOk(false);
        setConsoleMode(failure.issue === "adminToken" ? "connect" : "error");
      } finally {
        if (authenticationRequest.current === request)
          authenticationRequest.current = null;
        if (generation === authVersion.current) setStatus("ready");
      }
    },
    [clearWorkspace, consoleMode, settings],
  );
  const logout = useCallback(() => {
    authVersion.current += 1;
    const nextSettings = {
      ...settings,
      adminToken: "",
    };
    setSettings(nextSettings);
    persistSettings(nextSettings);
    clearWorkspace();
    setNotice(null);
    setMessage(t("已退出。"));
    setStatus("ready");
    setConnectionIssue(null);
    setConsoleMode("connect");
    setRefreshKey((value) => value + 1);
  }, [clearWorkspace, settings]);
  const clearConnectionFeedback = useCallback(() => {
    if (consoleMode !== "connect") return;
    setStatus("ready");
    setConnectionIssue(null);
    setMessage(t("未连接后台。"));
  }, [consoleMode]);
  const onApiBaseChange = useCallback(
    (value: string) => {
      authVersion.current += 1;
      clearWorkspace();
      setSettings((current) => ({
        ...current,
        apiBase: value,
      }));
      clearConnectionFeedback();
    },
    [clearConnectionFeedback, clearWorkspace],
  );
  const onAdminTokenChange = useCallback(
    (value: string) => {
      authVersion.current += 1;
      clearWorkspace();
      setSettings((current) => ({
        ...current,
        adminToken: value,
      }));
      clearConnectionFeedback();
    },
    [clearConnectionFeedback, clearWorkspace],
  );
  const onMessage = useCallback((nextMessage: string) => {
    setMessage(t(nextMessage));
    setNotice({ message: t(nextMessage), key: Date.now() });
  }, []);
  useEffect(() => {
    if (consoleMode !== "console") return;
    let cancelled = false;
    let verifying = false;
    const invalidate = () => {
      authVersion.current += 1;
      clearWorkspace();
      setConsoleMode("connect");
      setConnectionIssue("adminToken");
      setMessage(t("管理员口令不正确，请重新输入。"));
      setLinkOk(false);
      setStatus("ready");
    };
    const unsubscribe = subscribeAuthenticationFailures((failure) => {
      if (
        cancelled ||
        failure.apiBase !== settings.apiBase.trim().replace(/\/$/, "") ||
        failure.adminToken !== settings.adminToken.trim()
      )
        return;
      if (failure.path === "/api/v1/system/config") {
        invalidate();
        return;
      }
      // Upstream probes can return 401 too; verify the admin session before expiring it.
      if (verifying) return;
      verifying = true;
      const generation = authVersion.current;
      void loadSystemConfig(settings)
        .catch((error) => {
          if (
            !cancelled &&
            generation === authVersion.current &&
            error instanceof ApiRequestError &&
            (error.status === 401 || error.status === 403)
          )
            invalidate();
        })
        .finally(() => {
          verifying = false;
        });
    });
    return () => {
      cancelled = true;
      unsubscribe();
    };
  }, [clearWorkspace, consoleMode, settings]);

  useEffect(() => {
    if (settings.adminToken.trim()) void refreshData();
    return () => {
      authVersion.current += 1;
      workspaceVersion.current += 1;
    };
  }, []);
  const data = useMemo<AppDataContext>(
    () => ({
      settings,
      providers,
      providersLoaded,
      providerGroups,
      apiKeys,
      systemConfig,
      runtimeSettings,
      runtimeEnvPreview,
      status,
      linkOk,
      message,
      refreshKey,
      loadProviders,
      updateProviderEnabled,
      loadApiKeys,
      loadSettings,
      onApiBaseChange,
      onAdminTokenChange,
      onRefresh: refreshData,
      onLogout: logout,
      onMessage,
    }),
    [
      apiKeys,
      linkOk,
      loadApiKeys,
      loadSettings,
      loadProviders,
      updateProviderEnabled,
      logout,
      message,
      providerGroups,
      onAdminTokenChange,
      onApiBaseChange,
      onMessage,
      providers,
      providersLoaded,
      refreshData,
      refreshKey,
      runtimeEnvPreview,
      runtimeSettings,
      settings,
      status,
      systemConfig,
    ],
  );
  if (consoleMode === "checking" || consoleMode === "error")
    return (
      <Box
        sx={{
          minHeight: "100dvh",
          display: "grid",
          placeItems: "center",
          p: 3,
        }}
      >
        <Box
          sx={{
            display: "grid",
            gap: 2,
            justifyItems: "center",
            maxWidth: 480,
          }}
          role="status"
        >
          {consoleMode === "checking" ? (
            <>
              <CircularProgress size={28} />
              <Typography>{t("正在恢复连接…")}</Typography>
            </>
          ) : (
            <>
              <Alert severity="error">{message}</Alert>
              <Button onClick={() => void refreshData()}>{t("重试")}</Button>
              <Button
                variant="outlined"
                onClick={() => setConsoleMode("connect")}
              >
                {t("修改连接")}
              </Button>
            </>
          )}
        </Box>
      </Box>
    );
  return consoleMode === "console" ? (
    <TopShell data={data}>
      <Routes>
        <Route path="/" element={<Navigate to="/overview" replace />} />
        <Route
          path="/overview"
          element={
            <Suspense fallback={<OverviewSkeleton />}>
              <OverviewPage data={data} />
            </Suspense>
          }
        />
        <Route path="/keys" element={<KeysRoutePage data={data} />} />
        <Route path="/cli-auth" element={<CliAuthRoutePage data={data} />} />
        <Route path="/logs" element={<LogsRoutePage data={data} />} />
        <Route path="/upstreams" element={<UpstreamsPage data={data} />} />
        <Route path="/oauth" element={<OAuthRoutePage data={data} />} />
        <Route path="/models/*" element={<ModelsRoutePage data={data} />} />
        <Route
          path="/notifications"
          element={<NotificationsRoutePage data={data} />}
        />
        <Route path="/settings" element={<SettingsRoutePage data={data} />} />
        <Route path="/usage" element={<Navigate to="/overview" replace />} />
        <Route path="/prices" element={<LegacyPricesRedirect />} />
        <Route path="*" element={<Navigate to="/overview" replace />} />
      </Routes>
      <Snackbar
        key={notice?.key}
        open={!!notice}
        autoHideDuration={6000}
        anchorOrigin={{ vertical: "bottom", horizontal: "right" }}
        onClose={(_, reason) => {
          if (reason !== "clickaway") setNotice(null);
        }}
        message={notice?.message}
        action={
          <IconButton
            size="small"
            aria-label={t("关闭提示")}
            onClick={() => setNotice(null)}
            sx={{ color: "inherit" }}
          >
            <X fontSize="small" />
          </IconButton>
        }
      />
    </TopShell>
  ) : (
    <ConnectionGate
      settings={settings}
      status={status}
      message={message}
      issue={connectionIssue}
      onApiBaseChange={onApiBaseChange}
      onAdminTokenChange={onAdminTokenChange}
      onRefresh={refreshData}
    />
  );
}
function LegacyPricesRedirect() {
  const { search } = useLocation();
  return <Navigate to={`/models/prices${search}`} replace />;
}
export default function Root() {
  const [router, setRouter] = useState<ReturnType<
    typeof createBrowserRouter
  > | null>(null);
  useEffect(() => {
    const instance = createBrowserRouter([
      ...(PharosPrototypePage
        ? ["/prototype/pharos", "/prototype/redesign"].map((path) => ({
            path,
            element: (
              <Suspense fallback={<OverviewSkeleton />}>
                <PharosPrototypePage />
              </Suspense>
            ),
          }))
        : []),
      { path: "*", element: <ConsoleRoot /> },
    ]);
    setRouter(instance);
    return () => instance.dispose();
  }, []);
  return router ? <RouterProvider router={router} /> : null;
}
