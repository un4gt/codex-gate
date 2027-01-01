import AddOutlined from "@mui/icons-material/AddOutlined";
import CloseOutlined from "@mui/icons-material/CloseOutlined";
import MemoryOutlined from "@mui/icons-material/MemoryOutlined";
import RefreshOutlined from "@mui/icons-material/RefreshOutlined";
import SearchOutlined from "@mui/icons-material/SearchOutlined";
import Alert from "@mui/material/Alert";
import Box from "@mui/material/Box";
import Button from "@mui/material/Button";
import Checkbox from "@mui/material/Checkbox";
import Chip from "@mui/material/Chip";
import CircularProgress from "@mui/material/CircularProgress";
import Dialog from "@mui/material/Dialog";
import DialogActions from "@mui/material/DialogActions";
import DialogContent from "@mui/material/DialogContent";
import DialogTitle from "@mui/material/DialogTitle";
import IconButton from "@mui/material/IconButton";
import InputAdornment from "@mui/material/InputAdornment";
import Paper from "@mui/material/Paper";
import Stack from "@mui/material/Stack";
import TextField from "@mui/material/TextField";
import Typography from "@mui/material/Typography";
import { useEffect, useMemo, useState } from "react";

import { modelBrand } from "@/components/console/ModelIdentity";
import * as api from "@/lib/api";
import { useI18n } from "@/lib/i18n";
import type { ConnectionSettings } from "@/lib/types";

const MAX_RENDERED_MODEL_ROWS = 200;

const BRAND_LABELS: Record<string, string> = {
  openai: "OpenAI",
  anthropic: "Anthropic",
  google: "Google",
  deepseek: "DeepSeek",
  qwen: "Qwen",
  meta: "Meta",
  mistral: "Mistral",
  moonshot: "Moonshot",
  xai: "xAI",
  minimax: "MiniMax",
};

type ScopeFilter = "all" | "new" | "selected" | `brand:${string}`;

function parseManualModelInput(raw: string): string[] {
  return [
    ...new Set(
      raw
        .split(/[\s,，;；]+/)
        .map((item) => item.trim())
        .filter(Boolean),
    ),
  ];
}

export function UpstreamModelPicker(props: {
  remoteModels: string[];
  existingModels?: ReadonlySet<string>;
  customModels?: readonly string[];
  selectedModels: ReadonlySet<string>;
  disabled?: boolean;
  onChangeSelected: (next: Set<string>) => void;
  onAddCustomModels?: (names: string[]) => void;
}) {
  const { t } = useI18n();
  const [query, setQuery] = useState("");
  const [scope, setScope] = useState<ScopeFilter>("all");
  const [manualDraft, setManualDraft] = useState("");
  const [localCustomModels, setLocalCustomModels] = useState<string[]>([]);

  const remoteSet = useMemo(
    () => new Set(props.remoteModels),
    [props.remoteModels],
  );

  const allModels = useMemo(() => {
    const merged = new Set<string>(props.remoteModels);
    if (props.existingModels) {
      for (const item of props.existingModels) merged.add(item);
    }
    if (props.customModels) {
      for (const item of props.customModels) merged.add(item);
    }
    for (const item of localCustomModels) merged.add(item);
    for (const item of props.selectedModels) merged.add(item);
    return [...merged].sort((a, b) => a.localeCompare(b));
  }, [
    props.remoteModels,
    props.existingModels,
    props.customModels,
    localCustomModels,
    props.selectedModels,
  ]);

  const newModelsCount = useMemo(() => {
    if (!props.existingModels) return 0;
    let count = 0;
    for (const id of allModels) {
      if (remoteSet.has(id) && !props.existingModels.has(id)) count += 1;
    }
    return count;
  }, [allModels, props.existingModels, remoteSet]);

  const brandCounts = useMemo(() => {
    const counts = new Map<string, number>();
    for (const id of allModels) {
      const brand = modelBrand(id);
      if (brand) counts.set(brand, (counts.get(brand) ?? 0) + 1);
    }
    return [...counts.entries()].sort((a, b) => b[1] - a[1]);
  }, [allModels]);

  const normalizedQuery = query.trim().toLowerCase();
  const filteredModels = useMemo(() => {
    return allModels.filter((id) => {
      if (scope === "selected" && !props.selectedModels.has(id)) return false;
      if (
        scope === "new" &&
        (!remoteSet.has(id) || props.existingModels?.has(id))
      ) {
        return false;
      }
      if (scope.startsWith("brand:")) {
        const targetBrand = scope.slice("brand:".length);
        if (modelBrand(id) !== targetBrand) return false;
      }
      if (normalizedQuery && !id.toLowerCase().includes(normalizedQuery)) {
        return false;
      }
      return true;
    });
  }, [
    allModels,
    normalizedQuery,
    props.existingModels,
    props.selectedModels,
    remoteSet,
    scope,
  ]);

  const visibleModels = useMemo(
    () => filteredModels.slice(0, MAX_RENDERED_MODEL_ROWS),
    [filteredModels],
  );

  const allFilteredSelected =
    filteredModels.length > 0 &&
    filteredModels.every((id) => props.selectedModels.has(id));
  const anyFilteredSelected = filteredModels.some((id) =>
    props.selectedModels.has(id),
  );

  const toggleOne = (id: string, checked: boolean) => {
    const next = new Set(props.selectedModels);
    if (checked) next.add(id);
    else next.delete(id);
    props.onChangeSelected(next);
  };

  const selectFiltered = () => {
    const next = new Set(props.selectedModels);
    for (const id of filteredModels) next.add(id);
    props.onChangeSelected(next);
  };

  const unselectFiltered = () => {
    const next = new Set(props.selectedModels);
    for (const id of filteredModels) next.delete(id);
    props.onChangeSelected(next);
  };

  const clearAll = () => {
    props.onChangeSelected(new Set());
  };

  const manualCandidates = parseManualModelInput(manualDraft);
  const addManual = () => {
    if (manualCandidates.length === 0) return;
    setLocalCustomModels((current) => [
      ...new Set([...current, ...manualCandidates]),
    ]);
    props.onAddCustomModels?.(manualCandidates);
    const next = new Set(props.selectedModels);
    for (const id of manualCandidates) next.add(id);
    props.onChangeSelected(next);
    setManualDraft("");
  };

  return (
    <Stack spacing={1.5}>
      <TextField
        size="small"
        label={t("搜索模型")}
        placeholder={t("输入模型名或系列，例如 gpt-5 / claude / deepseek")}
        value={query}
        disabled={props.disabled}
        onChange={(event) => setQuery(event.target.value)}
        slotProps={{
          input: {
            startAdornment: (
              <InputAdornment position="start">
                <SearchOutlined fontSize="small" color="action" />
              </InputAdornment>
            ),
            endAdornment: query ? (
              <InputAdornment position="end">
                <IconButton
                  size="small"
                  aria-label={t("清空搜索")}
                  disabled={props.disabled}
                  onClick={() => setQuery("")}
                >
                  <CloseOutlined fontSize="small" />
                </IconButton>
              </InputAdornment>
            ) : undefined,
          },
        }}
      />

      <Stack
        direction="row"
        useFlexGap
        spacing={0.75}
        sx={{ flexWrap: "wrap", fontVariantNumeric: "tabular-nums" }}
      >
        <Chip
          size="small"
          color={scope === "all" ? "primary" : "default"}
          variant={scope === "all" ? "filled" : "outlined"}
          label={t("全部 ({{count}})", { count: allModels.length })}
          disabled={props.disabled}
          onClick={() => setScope("all")}
        />
        {props.existingModels ? (
          <Chip
            size="small"
            color={scope === "new" ? "primary" : "default"}
            variant={scope === "new" ? "filled" : "outlined"}
            label={t("新发现 ({{count}})", { count: newModelsCount })}
            disabled={props.disabled}
            onClick={() => setScope("new")}
          />
        ) : null}
        <Chip
          size="small"
          color={scope === "selected" ? "primary" : "default"}
          variant={scope === "selected" ? "filled" : "outlined"}
          label={t("已选 ({{count}})", { count: props.selectedModels.size })}
          disabled={props.disabled}
          onClick={() => setScope("selected")}
        />
        {brandCounts.length >= 2
          ? brandCounts.map(([brand, count]) => {
              const key: ScopeFilter = `brand:${brand}`;
              const active = scope === key;
              return (
                <Chip
                  key={brand}
                  size="small"
                  color={active ? "primary" : "default"}
                  variant={active ? "filled" : "outlined"}
                  label={`${BRAND_LABELS[brand] ?? brand} (${count})`}
                  disabled={props.disabled}
                  onClick={() => setScope(active ? "all" : key)}
                />
              );
            })
          : null}
      </Stack>

      <Box
        sx={{
          display: "flex",
          alignItems: "center",
          justifyContent: "space-between",
          gap: 1,
          flexWrap: "wrap",
        }}
      >
        <Typography
          variant="body2"
          color="text.secondary"
          sx={{ fontVariantNumeric: "tabular-nums" }}
        >
          {t("已选 {{selected}} / 共 {{total}} 个模型", {
            selected: props.selectedModels.size,
            total: allModels.length,
          })}
        </Typography>
        <Stack direction="row" spacing={0.5} sx={{ flexWrap: "wrap" }}>
          <Button
            size="small"
            variant="text"
            disabled={
              props.disabled ||
              filteredModels.length === 0 ||
              allFilteredSelected
            }
            onClick={selectFiltered}
          >
            {normalizedQuery || scope !== "all"
              ? t("全选筛选结果 ({{count}})", { count: filteredModels.length })
              : t("全选 ({{count}})", { count: filteredModels.length })}
          </Button>
          { (normalizedQuery || scope !== "all") && anyFilteredSelected ? (
            <Button
              size="small"
              variant="text"
              disabled={props.disabled}
              onClick={unselectFiltered}
            >
              {t("取消筛选结果")}
            </Button>
          ) : null}
          <Button
            size="small"
            variant="text"
            color="inherit"
            disabled={props.disabled || props.selectedModels.size === 0}
            onClick={clearAll}
          >
            {t("清空已选")}
          </Button>
        </Stack>
      </Box>

      <Paper
        variant="outlined"
        sx={{
          maxHeight: 288,
          overflowY: "auto",
          boxShadow: "none",
        }}
      >
        {filteredModels.length === 0 ? (
          <Box sx={{ p: 3, textAlign: "center" }}>
            <Typography variant="body2" color="text.secondary">
              {allModels.length === 0
                ? t("暂未发现模型，可在下方手动补充模型名称。")
                : t("没有匹配的模型，请调整搜索词或筛选标签。")}
            </Typography>
          </Box>
        ) : (
          <Stack>
            {visibleModels.map((id, index) => {
              const checked = props.selectedModels.has(id);
              const brand = modelBrand(id);
              const isExisting = props.existingModels?.has(id) ?? false;
              const inRemote = remoteSet.has(id);
              return (
                <Box
                  key={id}
                  component="label"
                  sx={{
                    display: "flex",
                    alignItems: "center",
                    gap: 1.25,
                    px: 1.5,
                    py: 0.75,
                    cursor: props.disabled ? "default" : "pointer",
                    borderTop: index === 0 ? 0 : 1,
                    borderColor: "divider",
                    bgcolor: checked ? "action.selected" : "transparent",
                    "&:hover": props.disabled
                      ? undefined
                      : { bgcolor: checked ? "action.selected" : "action.hover" },
                  }}
                >
                  <Checkbox
                    size="small"
                    checked={checked}
                    disabled={props.disabled}
                    onChange={(_, nextChecked) => toggleOne(id, nextChecked)}
                    sx={{ p: 0.5 }}
                  />
                  {brand ? (
                    <Box
                      component="span"
                      role="img"
                      aria-label={BRAND_LABELS[brand] ?? brand}
                      sx={{
                        display: "block",
                        width: 16,
                        height: 16,
                        flexShrink: 0,
                        bgcolor: "text.primary",
                        mask: `url(/brands/${brand}.svg) center / contain no-repeat`,
                      }}
                    />
                  ) : (
                    <MemoryOutlined
                      sx={{
                        fontSize: 16,
                        color: "text.secondary",
                        flexShrink: 0,
                      }}
                    />
                  )}
                  <Typography
                    component="span"
                    variant="body2"
                    title={id}
                    sx={{
                      flex: 1,
                      minWidth: 0,
                      overflow: "hidden",
                      textOverflow: "ellipsis",
                      whiteSpace: "nowrap",
                      fontFamily:
                        "ui-monospace, SFMono-Regular, Consolas, monospace",
                      fontSize: 13,
                    }}
                  >
                    {id}
                  </Typography>
                  {props.existingModels ? (
                    isExisting ? (
                      inRemote ? (
                        <Chip
                          size="small"
                          variant="outlined"
                          label={t("已保存")}
                        />
                      ) : (
                        <Chip
                          size="small"
                          color="warning"
                          variant="outlined"
                          label={t("远程未返回")}
                        />
                      )
                    ) : inRemote ? (
                      <Chip
                        size="small"
                        color="primary"
                        variant="outlined"
                        label={t("新发现")}
                      />
                    ) : (
                      <Chip
                        size="small"
                        variant="outlined"
                        label={t("手动添加")}
                      />
                    )
                  ) : null}
                </Box>
              );
            })}
            {filteredModels.length > MAX_RENDERED_MODEL_ROWS ? (
              <Box
                sx={{
                  px: 1.5,
                  py: 1,
                  borderTop: 1,
                  borderColor: "divider",
                  bgcolor: "action.hover",
                }}
              >
                <Typography
                  variant="caption"
                  color="text.secondary"
                  sx={{ fontVariantNumeric: "tabular-nums" }}
                >
                  {t(
                    "仅展示前 {{shown}} 项（共 {{total}} 项匹配），输入关键词可精确定位。",
                    {
                      shown: MAX_RENDERED_MODEL_ROWS,
                      total: filteredModels.length,
                    },
                  )}
                </Typography>
              </Box>
            ) : null}
          </Stack>
        )}
      </Paper>

      <Box sx={{ display: "flex", gap: 1, alignItems: "flex-start" }}>
        <TextField
          size="small"
          label={t("手动补充模型（可选，逗号或空格分隔）")}
          value={manualDraft}
          disabled={props.disabled}
          onChange={(event) => setManualDraft(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Enter" && manualCandidates.length > 0) {
              event.preventDefault();
              addManual();
            }
          }}
          sx={{ flex: 1 }}
        />
        <Button
          size="small"
          variant="outlined"
          startIcon={<AddOutlined />}
          disabled={props.disabled || manualCandidates.length === 0}
          onClick={addManual}
          sx={{ minHeight: 40, flexShrink: 0 }}
        >
          {t("添加")}
        </Button>
      </Box>
    </Stack>
  );
}

export function SyncUpstreamModelsDialog(props: {
  open: boolean;
  providerId: number;
  providerName: string;
  settings: ConnectionSettings;
  onClose: () => void;
  onSynced: () => Promise<void>;
}) {
  const { t } = useI18n();
  const [loading, setLoading] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  const [remoteModels, setRemoteModels] = useState<string[]>([]);
  const [existingSet, setExistingSet] = useState<Set<string>>(() => new Set());
  const [selectedSet, setSelectedSet] = useState<Set<string>>(() => new Set());
  const [loaded, setLoaded] = useState(false);

  const loadPreview = async (preserveSelection = false) => {
    setLoading(true);
    setError("");
    try {
      const preview = await api.previewExistingProviderModels(
        props.settings,
        props.providerId,
      );
      const existingNames = preview.existing_models.map(
        (item) => item.upstream_model,
      );
      setRemoteModels(preview.remote_models);
      setExistingSet(new Set(existingNames));
      if (!preserveSelection) {
        setSelectedSet(new Set(existingNames));
      }
      setLoaded(true);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    if (!props.open) return;
    setLoaded(false);
    setError("");
    setRemoteModels([]);
    setExistingSet(new Set());
    setSelectedSet(new Set());
    void loadPreview(false);
  }, [props.open, props.providerId]);

  const busy = loading || saving;

  const save = async () => {
    if (busy) return;
    setSaving(true);
    setError("");
    try {
      await api.syncProviderModels(props.settings, props.providerId, {
        selected_models: [...selectedSet],
        remote_models: remoteModels,
      });
      await props.onSynced();
      props.onClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  return (
    <Dialog
      open={props.open}
      onClose={busy ? undefined : props.onClose}
      fullWidth
      maxWidth="sm"
    >
      <Box
        sx={{
          display: "flex",
          alignItems: "center",
          justifyContent: "space-between",
          gap: 1,
          pr: 2,
        }}
      >
        <DialogTitle sx={{ flex: 1, minWidth: 0 }}>
          {t("同步模型")} · {props.providerName}
        </DialogTitle>
        <IconButton
          size="small"
          aria-label={t("关闭")}
          disabled={busy}
          onClick={props.onClose}
        >
          <CloseOutlined fontSize="small" />
        </IconButton>
      </Box>
      <DialogContent dividers>
        <Stack spacing={2}>
          <Typography variant="body2" color="text.secondary">
            {t(
              "已保存的模型默认保持勾选，新发现的远程模型按需勾选导入；取消勾选已保存模型将在保存后移除。",
            )}
          </Typography>
          {error ? (
            <Alert
              severity="error"
              action={
                !loaded ? (
                  <Button
                    color="inherit"
                    size="small"
                    disabled={busy}
                    startIcon={<RefreshOutlined />}
                    onClick={() => void loadPreview(false)}
                  >
                    {t("重试")}
                  </Button>
                ) : undefined
              }
            >
              {error}
            </Alert>
          ) : null}
          {loading && !loaded ? (
            <Box
              sx={{
                py: 5,
                display: "flex",
                flexDirection: "column",
                alignItems: "center",
                gap: 1.5,
              }}
            >
              <CircularProgress size={28} aria-label={t("正在获取远程模型…")} />
              <Typography variant="body2" color="text.secondary">
                {t("正在获取远程模型…")}
              </Typography>
            </Box>
          ) : null}
          {loaded ? (
            <UpstreamModelPicker
              remoteModels={remoteModels}
              existingModels={existingSet}
              selectedModels={selectedSet}
              disabled={busy}
              onChangeSelected={setSelectedSet}
            />
          ) : null}
        </Stack>
      </DialogContent>
      <DialogActions sx={{ justifyContent: "space-between", px: 3, py: 2 }}>
        <Button
          size="small"
          variant="text"
          startIcon={<RefreshOutlined />}
          disabled={busy}
          onClick={() => void loadPreview(loaded)}
        >
          {t("刷新远程列表")}
        </Button>
        <Stack direction="row" spacing={1}>
          <Button variant="outlined" disabled={busy} onClick={props.onClose}>
            {t("取消")}
          </Button>
          <Button
            variant="contained"
            loading={saving}
            disabled={busy || !loaded}
            onClick={() => void save()}
          >
            {t("保存所选模型 ({{count}})", { count: selectedSet.size })}
          </Button>
        </Stack>
      </DialogActions>
    </Dialog>
  );
}
