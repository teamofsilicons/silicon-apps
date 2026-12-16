import { Badge } from "@teamofsilicons/silicon-ui/badge";
import { LEVEL_OPTIONS, LEVELS } from "@/lib/friendliness";
import { ChoiceMenu } from "./choice-menu";

export function FriendlyBadge({ level }: { level?: number | null }) {
  if (!level || !LEVELS[level - 1]) return null;
  return <span title={LEVELS[level - 1]}><Badge size="sm" tone="success">Silicon Friendly L{level}</Badge></span>;
}

export function LevelFilter({ minimum, href }: { minimum: string; href: (value: string) => string }) {
  const options = LEVEL_OPTIONS.map(({ value, label }) => ({
    label: minimum && value === minimum ? label.split(" · ")[0] : label,
    href: href(value),
    current: value === minimum,
  }));
  return <ChoiceMenu id="friendly-level" label="Silicon Friendly" options={options} />;
}
