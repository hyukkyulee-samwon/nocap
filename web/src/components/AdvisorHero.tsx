import { memo } from 'react';
import type { AutoFailoverResponse, BurnRecommendation, ProtectedCapacityPolicy, PublicAccount } from '../types';
import type { Lang } from '../i18n';
import { ThreeChannelMixer } from './ThreeChannelMixer';

export interface AdvisorHeroProps {
  recommendations: BurnRecommendation[];
  accounts: PublicAccount[];
  lang: Lang;
  privacy: boolean;
  activatingId?: string | null;
  onDiscover: () => void;
  onAddAccount: () => void;
  onSelectAccount: (id: string) => void;
  onActivateCodex?: (acc: PublicAccount) => void;
  onActivateClaude?: (acc: PublicAccount) => void;
  onOpenClaudeApp?: (acc: PublicAccount) => void;
  onActivateAntigravity?: (acc: PublicAccount) => void;
  onOpenUsage?: (acc: PublicAccount) => void;
  onJumpToValue?: () => void;
  autoFailover?: AutoFailoverResponse | null;
  onOpenAutoFailover?: () => void;
  previewOffsetMins?: number | null;
  onClearPreview?: () => void;
  protectedCapacity?: ProtectedCapacityPolicy[];
  onUpdateProtectedCapacity?: (policies: ProtectedCapacityPolicy[]) => Promise<void> | void;
  presentationMode?: boolean;
  activeRunningCount?: number;
  pendingApprovalsCount?: number;
  onOpenRelay?: () => void;
}

export const AdvisorHero = memo(function AdvisorHero(props: AdvisorHeroProps) {
  return <ThreeChannelMixer {...props} />;
});
