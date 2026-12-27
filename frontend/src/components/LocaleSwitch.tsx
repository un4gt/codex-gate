import { useI18n, type Locale } from "@/lib/i18n";
import Box from "@mui/material/Box";
import Button from "@mui/material/Button";

const LOCALES: Locale[] = ["zh", "en"];

export function LocaleSwitch() {
  const { t, locale, setLocale, isSwitching } = useI18n();

  return (
    <Box
      sx={{
        display: "inline-flex",
        maxWidth: "100%",
        alignItems: "center",
        gap: "2px",
        borderRadius: "6px",
        border: "1px solid var(--mui-palette-divider)",
        backgroundColor: "var(--mui-palette-background-paper)",
        padding: "2px",
      }}
      role="group"
      aria-label={t("切换语言")}
    >
      {LOCALES.map((item) => {
        const active = locale === item;
        return (
          <Button
            key={item}
            type="button"
            size="small"
            variant="text"
            aria-pressed={active}
            sx={{
              minWidth: 0,
              minHeight: 24,
              height: 24,
              px: 1.1,
              py: 0,
              borderRadius: "4px",
              fontSize: "0.75rem",
              lineHeight: 1.2,
              fontWeight: active ? 600 : 400,
              backgroundColor: active
                ? "var(--mui-palette-action-selected)"
                : "transparent",
              color: active
                ? "var(--mui-palette-primary-main)"
                : "var(--mui-palette-text-secondary)",
              boxShadow: "none",
              "&:hover": {
                backgroundColor: active
                  ? "var(--mui-palette-action-selected)"
                  : "var(--mui-palette-action-hover)",
                color: active
                  ? "var(--mui-palette-primary-main)"
                  : "var(--mui-palette-text-primary)",
              },
            }}
            onClick={() => setLocale(item)}
            disabled={isSwitching && !active}
            title={item === "zh" ? t("切换到中文") : t("Switch to English")}
          >
            {item === "zh" ? "ZH" : "EN"}
          </Button>
        );
      })}
    </Box>
  );
}
