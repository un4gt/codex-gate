import Box from "@mui/material/Box";

const logoSrc = "/faro-logo.svg";

export function FaroLogo({ size }: { size: number }) {
  return (
    <Box
      component="img"
      src={logoSrc}
      alt=""
      aria-hidden="true"
      width={size}
      height={size}
      sx={{ display: "block", flexShrink: 0, width: size, height: size }}
    />
  );
}
