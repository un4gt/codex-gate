import Box from "@mui/material/Box";
import Card from "@mui/material/Card";
import CardContent from "@mui/material/CardContent";
import Grid from "@mui/material/Grid";
import Skeleton from "@mui/material/Skeleton";
import Typography from "@mui/material/Typography";
import { useI18n } from "@/lib/i18n";
import { TableSkeleton } from "./TableSkeleton";

export function OverviewSkeleton() {
  const { t } = useI18n();

  return (
    <Box
      sx={{ display: "flex", flexDirection: "column", gap: 2.25 }}
      aria-busy="true"
      aria-label={t("正在加载总览")}
    >
      <Box
        aria-label={t("用量概览")}
        sx={{
          display: "grid",
          gridTemplateColumns: {
            xs: "repeat(2, minmax(0, 1fr))",
            md: "repeat(4, minmax(0, 1fr))",
          },
          gap: 2.25,
        }}
      >
        {Array.from({ length: 4 }, (_, index) => (
          <Card key={`overview-metric-${index}`}>
            <CardContent sx={{ px: 2.75, py: 2.25, "&:last-child": { pb: 2.25 } }}>
              <Skeleton animation="wave" width={index % 2 ? 52 : 68} height={18} />
              <Skeleton
                animation="wave"
                width={index % 2 ? 96 : 80}
                height={34}
                sx={{ mt: 0.75 }}
              />
              <Skeleton animation="wave" width="58%" height={16} sx={{ mt: 0.75 }} />
            </CardContent>
          </Card>
        ))}
      </Box>

      <Grid container spacing={2.25}>
        <Grid size={{ xs: 12, lg: 6 }}>
          <Card>
            <CardContent sx={{ px: 2.75, py: 2.25, "&:last-child": { pb: 2.25 } }}>
              <Typography component="h2" variant="h2">
                {t("请求趋势")}
              </Typography>
              <Skeleton
                animation="wave"
                variant="rounded"
                height={185}
                sx={{ mt: 1.5 }}
              />
            </CardContent>
          </Card>
        </Grid>
        <Grid size={{ xs: 12, lg: 6 }}>
          <Card>
            <CardContent sx={{ px: 2.75, py: 2.25, "&:last-child": { pb: 2.25 } }}>
              <Typography component="h2" variant="h2">
                {t("用量趋势")}
              </Typography>
              <Skeleton
                animation="wave"
                variant="rounded"
                height={185}
                sx={{ mt: 1.5 }}
              />
            </CardContent>
          </Card>
        </Grid>
      </Grid>

      <Grid container spacing={2.25}>
        <Grid size={{ xs: 12, lg: 8 }}>
          <Card>
            <CardContent sx={{ px: 2.75, py: 2.25, "&:last-child": { pb: 2 } }}>
              <Typography component="h2" variant="h2">
                {t("用量分布")}
              </Typography>
              <TableSkeleton
                ariaLabel={t("用量分布")}
                rows={4}
                minWidth={520}
                containerSx={{ maxHeight: 240, mt: 1.25 }}
                columns={[
                  { label: t("模型") },
                  { label: t("请求 / 成功率"), align: "right", skeletonWidth: 48 },
                  { label: "Token", align: "right", skeletonWidth: 64 },
                  { label: t("花费"), align: "right", skeletonWidth: 52 },
                ]}
              />
            </CardContent>
          </Card>
        </Grid>
        <Grid size={{ xs: 12, lg: 4 }}>
          <Card sx={{ height: "100%" }}>
            <CardContent sx={{ px: 2.75, py: 2.25, "&:last-child": { pb: 2.25 } }}>
              <Typography component="h2" variant="h2">
                {t("渠道健康")}
              </Typography>
              <Skeleton animation="wave" height={24} sx={{ mt: 2 }} />
              <Skeleton animation="wave" height={24} sx={{ mt: 1.25 }} />
              <Skeleton animation="wave" height={24} sx={{ mt: 1.25 }} />
            </CardContent>
          </Card>
        </Grid>
      </Grid>
    </Box>
  );
}
