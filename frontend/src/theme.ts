import { createTheme } from "@mui/material/styles";

export const theme = createTheme({
  cssVariables: { colorSchemeSelector: "data-color-scheme" },
  colorSchemes: {
    light: {
      palette: {
        primary: {
          main: "#b25500",
          light: "#cc6b14",
          dark: "#8c4200",
          contrastText: "#fffbf4",
        },
        secondary: {
          main: "#0d9488",
          contrastText: "#ffffff",
        },
        info: { main: "#3b5fdc" },
        success: { main: "#187d39" },
        warning: { main: "#b5830c" },
        error: { main: "#cf4444" },
        background: { default: "#fafaf8", paper: "#ffffff" },
        text: { primary: "#1d2028", secondary: "#707784" },
        divider: "#e7e5de",
        action: {
          hover: "rgba(29, 32, 40, 0.04)",
          selected: "rgba(178, 85, 0, 0.08)",
        },
      },
    },
    dark: {
      palette: {
        primary: {
          main: "#da8844",
          light: "#e5a065",
          dark: "#b86d2e",
          contrastText: "#190f09",
        },
        secondary: {
          main: "#16a99b",
          contrastText: "#061b18",
        },
        info: { main: "#6789f0" },
        success: { main: "#2aa85e" },
        warning: { main: "#d49b27" },
        error: { main: "#e26a6a" },
        background: { default: "#15171c", paper: "#1c1f26" },
        text: { primary: "#f1f3f7", secondary: "#949ca9" },
        divider: "#2b303a",
        action: {
          hover: "rgba(241, 243, 247, 0.05)",
          selected: "rgba(218, 136, 68, 0.15)",
        },
      },
    },
  },
  spacing: 8,
  // Base 4px unit so sx borderRadius: 2 -> 8px panel, 1.5 -> 6px control, 1 -> 4px inner thumb
  shape: { borderRadius: 4 },
  typography: {
    fontFamily: 'Inter, "Noto Sans SC Variable", "PingFang SC", "Microsoft YaHei", sans-serif',
    h1: { fontSize: 18, fontWeight: 600, letterSpacing: "-0.015em" },
    h2: { fontSize: 14, fontWeight: 600 },
    h3: { fontSize: 14, fontWeight: 600 },
    subtitle1: { fontSize: 14, fontWeight: 600 },
    body1: { fontSize: 13 },
    body2: { fontSize: 13 },
    caption: { fontSize: 12 },
    button: { textTransform: "none", fontSize: 13, fontWeight: 500 },
  },
  transitions: {
    duration: {
      shortest: 120,
      shorter: 120,
      short: 150,
      standard: 180,
      enteringScreen: 180,
      leavingScreen: 120,
    },
  },
  components: {
    MuiCssBaseline: {
      styleOverrides: {
        "@font-face": {
          fontFamily: "Noto Sans SC Variable",
          src: 'url("/fonts/NotoSansSC-Variable.woff2") format("woff2")',
          fontStyle: "normal",
          fontWeight: "100 900",
          fontDisplay: "swap",
        },
        // 全局隐藏滚动条（保留滚动能力）
        "*": { scrollbarWidth: "none", msOverflowStyle: "none" },
        "*::-webkit-scrollbar": { display: "none", width: 0, height: 0 },
        body: { fontVariantNumeric: "tabular-nums" },
        "#root": { minHeight: "100dvh" },
        "code, pre": {
          fontFamily: 'ui-monospace, "Cascadia Code", SFMono-Regular, Consolas, monospace',
        },
        a: { color: "inherit", textDecoration: "none" },
        "h1, h2, h3, p, dl, dd": { margin: 0 },
        "@media (prefers-reduced-motion: reduce)": {
          "*, *::before, *::after": {
            animationDuration: "0.01ms !important",
            animationIterationCount: "1 !important",
            transitionDuration: "0.01ms !important",
            scrollBehavior: "auto !important",
          },
        },
      },
    },
    MuiPaper: {
      defaultProps: { elevation: 0 },
      styleOverrides: {
        root: { backgroundImage: "none" },
        outlined: {
          borderRadius: 8,
          borderColor: "var(--mui-palette-divider)",
        },
      },
    },
    MuiCard: {
      defaultProps: { variant: "outlined", elevation: 0 },
      styleOverrides: {
        root: {
          backgroundImage: "none",
          borderRadius: 8,
          borderColor: "var(--mui-palette-divider)",
          boxShadow: "none",
        },
      },
    },
    MuiCardHeader: {
      styleOverrides: {
        root: { padding: "18px 22px 12px" },
        title: { fontSize: 14, fontWeight: 600 },
        subheader: { fontSize: 12, marginTop: 2 },
        action: { margin: 0, alignSelf: "center" },
      },
    },
    MuiCardContent: {
      styleOverrides: {
        root: { padding: "18px 22px", "&:last-child": { paddingBottom: 18 } },
      },
    },
    MuiButton: {
      defaultProps: { variant: "contained", disableElevation: true, size: "small" },
      styleOverrides: {
        root: {
          gap: 6,
          minHeight: 32,
          borderRadius: 6,
          boxShadow: "none",
          "& .MuiSvgIcon-root": { fontSize: 16 },
          transition: "background-color 120ms, color 120ms, border-color 120ms",
        },
        outlined: {
          borderColor: "var(--mui-palette-divider)",
          "&:hover": {
            borderColor: "color-mix(in srgb, var(--mui-palette-text-primary) 24%, var(--mui-palette-divider))",
            backgroundColor: "var(--mui-palette-action-hover)",
          },
        },
      },
    },
    MuiIconButton: {
      defaultProps: { size: "small" },
      styleOverrides: {
        root: {
          padding: 6,
          borderRadius: 6,
          "& .MuiSvgIcon-root": { fontSize: 17 },
        },
      },
    },
    MuiSvgIcon: { styleOverrides: { fontSizeMedium: { fontSize: 20 } } },
    MuiTextField: { defaultProps: { size: "small", fullWidth: true } },
    MuiFormControl: { defaultProps: { size: "small", variant: "outlined" } },
    MuiSelect: { defaultProps: { size: "small", variant: "outlined" } },
    MuiFormLabel: { styleOverrides: { root: { fontSize: 13 } } },
    MuiOutlinedInput: {
      styleOverrides: {
        root: {
          borderRadius: 6,
          backgroundColor: "var(--mui-palette-background-paper)",
          "& .MuiOutlinedInput-notchedOutline": {
            borderColor: "var(--mui-palette-divider)",
          },
          "&:hover .MuiOutlinedInput-notchedOutline": {
            borderColor: "color-mix(in srgb, var(--mui-palette-text-primary) 28%, var(--mui-palette-divider))",
          },
          "&.Mui-focused .MuiOutlinedInput-notchedOutline": {
            borderWidth: 1.5,
          },
        },
      },
    },
    MuiInputBase: {
      styleOverrides: {
        root: {
          fontSize: 13,
          "& > .MuiSvgIcon-root:first-of-type": {
            marginRight: 8,
            color: "var(--mui-palette-text-secondary)",
            flexShrink: 0,
          },
          "@media (pointer: coarse)": { minHeight: 44 },
        },
      },
    },
    MuiInputAdornment: {
      styleOverrides: {
        positionStart: {
          color: "var(--mui-palette-text-secondary)",
        },
      },
    },
    MuiChip: {
      defaultProps: { size: "small", variant: "outlined" },
      styleOverrides: {
        root: {
          borderRadius: 6,
          height: 22,
          fontSize: 11.5,
          fontWeight: 500,
        },
        outlined: {
          "&.MuiChip-colorDefault": {
            borderColor: "var(--mui-palette-divider)",
          },
        },
      },
    },
    MuiSkeleton: {
      styleOverrides: {
        wave: {
          "&::after": {
            background:
              "linear-gradient(90deg, transparent, color-mix(in srgb, var(--mui-palette-text-primary) 8%, transparent), transparent)",
          },
        },
      },
    },
    MuiTableContainer: {
      styleOverrides: {
        root: { maxWidth: "100%", overflowX: "auto", borderRadius: 8 },
      },
    },
    MuiTableCell: {
      styleOverrides: {
        root: {
          padding: "13px 18px",
          fontSize: 13,
          borderColor: "var(--mui-palette-divider)",
        },
        sizeSmall: {
          padding: "11px 16px",
        },
        head: {
          fontWeight: 600,
          fontSize: 12,
          color: "var(--mui-palette-text-secondary)",
          whiteSpace: "nowrap",
          backgroundColor:
            "color-mix(in srgb, var(--mui-palette-text-primary) 2.4%, var(--mui-palette-background-paper))",
        },
      },
    },
    MuiDrawer: {
      defaultProps: { transitionDuration: { enter: 180, exit: 120 } },
      styleOverrides: {
        paper: {
          backgroundImage: "none",
          borderColor: "var(--mui-palette-divider)",
        },
      },
    },
    MuiDialog: {
      defaultProps: {
        transitionDuration: { enter: 180, exit: 120 },
        fullWidth: true,
        maxWidth: "sm",
      },
      styleOverrides: {
        paper: {
          borderRadius: 8,
          border: "1px solid var(--mui-palette-divider)",
          boxShadow: "0 12px 32px -12px rgba(0, 0, 0, 0.18)",
        },
      },
    },
    MuiDialogContent: {
      styleOverrides: {
        root: ({ theme }) => ({
          // Keep floating labels inside the scroll viewport below a dialog title.
          ".MuiDialogTitle-root + &:not(.MuiDialogContent-dividers)": {
            paddingTop: theme.spacing(2),
          },
        }),
      },
    },
    MuiCollapse: { defaultProps: { timeout: 150 } },
    MuiLinearProgress: {
      styleOverrides: { root: { borderRadius: 6, height: 5 } },
    },
    MuiTabs: {
      styleOverrides: {
        root: { minHeight: 38 },
        indicator: { height: 2, borderRadius: 2 },
      },
    },
    MuiTab: {
      styleOverrides: {
        root: {
          textTransform: "none",
          minHeight: 38,
          fontSize: 13,
          fontWeight: 500,
          padding: "8px 14px",
        },
      },
    },
    MuiAlert: {
      styleOverrides: {
        root: { padding: "4px 14px", fontSize: 13, borderRadius: 8, alignItems: "center" },
        icon: { padding: "6px 0", marginRight: 8, "& .MuiSvgIcon-root": { fontSize: 18 } },
        message: { padding: "6px 0" },
      },
    },
    MuiAlertTitle: { styleOverrides: { root: { fontSize: 13, marginBottom: 2 } } },
    MuiToggleButtonGroup: { defaultProps: { size: "small" } },
    MuiToggleButton: {
      styleOverrides: {
        root: {
          padding: "4px 11px",
          fontSize: 12,
          borderRadius: 6,
          textTransform: "none",
          lineHeight: 1.5,
          borderColor: "var(--mui-palette-divider)",
        },
      },
    },
    MuiTableRow: {
      styleOverrides: {
        root: { "&:last-child > .MuiTableCell-body": { borderBottom: 0 } },
      },
    },
    MuiAccordion: {
      defaultProps: { disableGutters: true, elevation: 0 },
      styleOverrides: {
        root: {
          border: "1px solid var(--mui-palette-divider)",
          borderRadius: 8,
          "&::before": { display: "none" },
        },
      },
    },
    MuiAccordionSummary: {
      styleOverrides: {
        root: { minHeight: 46, padding: "0 18px", fontSize: 14, fontWeight: 600 },
        content: { margin: "12px 0" },
      },
    },
    MuiAccordionDetails: { styleOverrides: { root: { padding: "0 18px 18px" } } },
    MuiFormHelperText: { styleOverrides: { root: { fontSize: 11.5, marginTop: 3 } } },
  },
});
