export type Lang = 'ko' | 'en';

/** Pick the Korean or English variant: `pick(lang, '저장', 'Save')`. */
export const pick = <T,>(lang: Lang, ko: T, en: T): T => (lang === 'ko' ? ko : en);
/** Curried `pick` for components: `const t = tr(lang); t('저장', 'Save')`. */
export const tr = (lang: Lang) => <T,>(ko: T, en: T): T => (lang === 'ko' ? ko : en);

export const TASK_OPTIONS: { id: string; ko: string; en: string }[] = [
  ['all', '전체', 'All'], ['coding', '코딩', 'Coding'], ['agent', '에이전트', 'Agent'],
  ['refactoring', '리팩토링', 'Refactor'], ['reasoning', '추론', 'Reasoning'], ['writing', '문서', 'Writing'],
].map(([id, ko, en]) => ({ id, ko, en }));

const PAIRS = {
  discover: ['로컬 감지', 'Discover'],
  refresh: ['새로고침', 'Refresh'],
  addAccount: ['계정 추가', 'Add Account'],
  privacyOn: ['프라이버시 마스크 켜짐', 'Privacy Mask On'],
  privacyOff: ['프라이버시 마스크', 'Privacy Mask'],
  totalAvailable: ['총 가용 토큰', 'Total Available'],
  bankedResets: ['Banked Reset', 'Banked Resets'],
  renewals7d: ['7일 내 재결제', 'Renewals (7d)'],
  monthlyCost: ['월 구독료', 'Monthly Spend'],
  nextToBurn: ['지금 먼저 소진할 계정', 'COOK FIRST'],
  timelineTitle: ['임박한 만료 · 리셋', 'Upcoming Deadlines'],
  timelineEmpty: ['향후 30일 내 예정된 만료나 리셋이 없습니다.', 'No expiries or resets in the next 30 days.'],
  all: ['전체', 'All'],
  byService: ['서비스별', 'By Provider'],
  byPriority: ['우선순위순', 'Burn Order'],
  forecastTitle: ['Reset Radar', 'Reset Radar'],
  promoTitle: ['프로모션', 'Promos'],
  watchlistTitle: ['워치리스트', 'Watchlist'],
  feedTitle: ['실시간 피드', 'Feed'],
  add: ['추가', 'Add'],
  loading: ['불러오는 중...', 'Loading...'],
  noAccounts: ['연결된 계정이 없습니다. 우측 상단에서 계정을 추가해 보세요.', 'No accounts connected yet. Add an account to start tracking.'],
  perksTitle: ['구독 혜택', 'Subscription Perks'],
  perksEmpty: ['이 요금제에서 확인된 혜택이 없습니다.', 'No known perks for this plan.'],
  perkAvailable: ['사용 가능', 'Available'],
  perkCaveat: ['조건부', 'With caveats'],
  perkUnavailableInRegion: ['이 지역에서 사용 불가', 'Not available in your region'],
  perkClaimed: ['수령 완료', 'Claimed'],
  perkMarkClaimed: ['수령 완료로 표시', 'Mark as claimed'],
  perkMarkUnclaimed: ['미수령으로 되돌리기', 'Mark as unclaimed'],
  perkClaimAction: ['혜택 받기', 'Claim perk'],
  perkNeedsClaim: ['직접 수령 필요', 'Claim required'],
  perkUnclaimedCount: ['미수령 혜택', 'Unclaimed perks'],
  perkResetsMonthly: ['매달 소멸', 'Resets monthly'],
  perkFamilyShareable: ['가족 공유 가능', 'Family shareable'],
  perkMonthlyCredit: ['월 API 크레딧', 'Monthly API credit'],
  perkTierAmbiguous: ['요금제를 정확히 확인하지 못했습니다. 계정 설정에서 요금제를 지정해 주세요.', "Couldn't pin down this plan. Set the plan in account settings."],
  regionTitle: ['국가 · 지역', 'Country & Region'],
  regionLabel: ['기본 국가', 'Default country'],
  regionAuto: ['자동 감지', 'Auto-detect'],
  regionResolved: ['적용된 국가', 'Using'],
  regionHint: ['국가에 따라 받을 수 있는 혜택이 달라집니다.', 'Which perks you can get depends on your country.'],
  regionOverride: ['이 계정의 국가', 'Country for this account'],
  regionOther: ['기타', 'Other'],
  regionSaved: ['지역 설정을 저장했습니다.', 'Region saved.'],
  perkCreditExpiry: ['혜택 크레딧 만료', 'Perk credit expiry'],
  perkCreditExpiryNotify: ['혜택 크레딧 만료 알림', 'Perk credit expiry reminders'],
  perkCreditExpiryHint: ['매월 소멸되는 크레딧이 만료되기 전에 알려 드립니다.', 'Get a heads-up before monthly perk credits lapse.'],
  perkCreditExpiringSoon: ['곧 소멸되는 혜택 크레딧', 'Perk credits expiring soon'],
} satisfies Record<string, [string, string]>;

type TextTable = { readonly [K in keyof typeof PAIRS]: string };
const table = (i: 0 | 1) =>
  Object.fromEntries(Object.entries(PAIRS).map(([k, v]) => [k, v[i]])) as TextTable;

export const TEXT: { readonly ko: TextTable; readonly en: TextTable } = { ko: table(0), en: table(1) };
