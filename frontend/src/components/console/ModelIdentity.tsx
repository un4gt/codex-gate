import Check from "@mui/icons-material/CheckOutlined";
import Copy from "@mui/icons-material/ContentCopyOutlined";
import Cpu from "@mui/icons-material/MemoryOutlined";
import Box from "@mui/material/Box";
import Button from "@mui/material/Button";
import IconButton from "@mui/material/IconButton";
import Tooltip from "@mui/material/Tooltip";
import Typography from "@mui/material/Typography";
import { useState } from "react";

import { useI18n } from "@/lib/i18n";
import type { ModelDisplay } from "@/lib/types";

const brands: Record<string, string> = {
  openai: "openai",
  anthropic: "anthropic",
  google: "google",
  "google-deepmind": "google",
  deepseek: "deepseek",
  alibaba: "qwen",
  qwen: "qwen",
  meta: "meta",
  "meta-llama": "meta",
  mistral: "mistral",
  mistralai: "mistral",
  moonshot: "moonshot",
  moonshotai: "moonshot",
  "moonshot-ai": "moonshot",
  xai: "xai",
  "x-ai": "xai",
  minimax: "minimax",
};
export function modelBrand(id: string, brand?: string): string | null {
  if (brand) return brands[brand.toLowerCase()] ?? null;
  const name = id.toLowerCase().split("/").pop() ?? "";
  if (/^(gpt-|chatgpt-|o[134](?:-|$))/.test(name)) return "openai";
  if (name.startsWith("claude")) return "anthropic";
  if (name.startsWith("gemini") || name.startsWith("gemma")) return "google";
  if (name.startsWith("deepseek")) return "deepseek";
  if (name.startsWith("qwen")) return "qwen";
  if (name.startsWith("llama")) return "meta";
  if (/^(mistral|mixtral|codestral)/.test(name)) return "mistral";
  if (/^(kimi|moonshot)/.test(name)) return "moonshot";
  if (name.startsWith("grok")) return "xai";
  if (name.startsWith("minimax")) return "minimax";
  return null;
}
export function ModelIdentity({
  id,
  display,
  onOpen,
}: {
  id: string;
  display?: ModelDisplay | null;
  onOpen?: () => void;
}) {
  const { t } = useI18n();
  const [copied, setCopied] = useState(false);
  const [error, setError] = useState(false);
  const name = display?.display_name || id;
  const brand = modelBrand(id, display?.brand);
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(id);
      setCopied(true);
      setError(false);
    } catch {
      setError(true);
    }
  };
  const label = (
    <Box sx={{ minWidth: 0, textAlign: "left" }}>
      <Typography
        component="span"
        variant="body2"
        sx={{
          display: "block",
          overflow: "hidden",
          textOverflow: "ellipsis",
          whiteSpace: "nowrap",
          fontSize: 13,
          fontWeight: 500,
          lineHeight: 1.35,
          color: "inherit",
        }}
        title={name}
      >
        {name}
      </Typography>
      {name !== id ? (
        <Typography
          component="span"
          variant="caption"
          color="text.secondary"
          sx={{
            display: "block",
            overflow: "hidden",
            textOverflow: "ellipsis",
            whiteSpace: "nowrap",
            fontFamily: "ui-monospace, SFMono-Regular, Consolas, monospace",
            fontSize: 11,
          }}
          title={id}
        >
          {id}
        </Typography>
      ) : null}
    </Box>
  );
  return (
    <Box
      sx={{
        display: "inline-flex",
        alignItems: "center",
        gap: 1,
        maxWidth: "100%",
        minWidth: 0,
        "&:hover [data-copy-id='true'], &:focus-within [data-copy-id='true']": {
          opacity: 1,
        },
      }}
    >
      {brand ? (
        <Box
          component="span"
          role="img"
          aria-label={display?.brand || brand}
          sx={{
            display: "block",
            width: 18,
            height: 18,
            flexShrink: 0,
            bgcolor: "text.primary",
            mask: `url(/brands/${brand}.svg) center / contain no-repeat`,
          }}
        />
      ) : (
        <Cpu
          fontSize="small"
          aria-label={t("通用模型")}
          sx={{ fontSize: 18, color: "text.secondary", flexShrink: 0 }}
        />
      )}
      {onOpen ? (
        <Button
          variant="text"
          color="inherit"
          onClick={onOpen}
          title={id}
          sx={{
            minWidth: 0,
            minHeight: 28,
            height: "auto",
            justifyContent: "flex-start",
            px: 0,
            py: 0.25,
            color: "text.primary",
            "&:hover": {
              bgcolor: "transparent",
              color: "primary.main",
            },
          }}
        >
          {label}
        </Button>
      ) : (
        <Box sx={{ minWidth: 0, color: "text.primary" }}>{label}</Box>
      )}
      <Tooltip
        title={t(
          error ? "复制失败，请手动复制 ID" : copied ? "已复制" : "复制模型 ID",
        )}
      >
        <IconButton
          size="small"
          data-copy-id="true"
          aria-label={t("复制模型 ID {{id}}", { id })}
          onClick={() => void copy()}
          onBlur={() => setCopied(false)}
          sx={{
            p: 0.375,
            color: copied ? "success.main" : "text.secondary",
            opacity: copied ? 1 : 0.45,
            transition: "opacity 120ms ease, color 120ms ease",
            "& .MuiSvgIcon-root": { fontSize: 14 },
          }}
        >
          {copied ? <Check fontSize="small" /> : <Copy fontSize="small" />}
        </IconButton>
      </Tooltip>
    </Box>
  );
}
