use super::models::{
    ActiveHours, BotPermissionMode, BotSchedule, BotScheduleKind, BotTemplate, CreateBotRequest,
    DEFAULT_MAX_OUTPUT_BYTES, DEFAULT_MAX_QUOTA_AGE_SECS, QuotaGatePolicy, QuotaTriggerMode,
};

fn cron_schedule(expr: &str, start_hour: u8, end_hour: u8) -> BotSchedule {
    BotSchedule {
        schedule: BotScheduleKind::Cron {
            expr: expr.to_owned(),
        },
        active_hours: Some(ActiveHours {
            start_hour,
            end_hour,
        }),
        timezone: "local".to_owned(),
        catch_up_missed: true,
    }
}

fn conservative_gate(
    min_surplus_pct: f64,
    require_5h_headroom_pct: f64,
    max_runs_per_day: u32,
) -> QuotaGatePolicy {
    QuotaGatePolicy {
        max_quota_age_secs: DEFAULT_MAX_QUOTA_AGE_SECS,
        min_surplus_pct,
        safety_margin_pct: 10.0,
        require_5h_headroom_pct,
        trigger: QuotaTriggerMode::ScheduleOnly,
        max_runs_per_day,
        max_daily_spend_usd: None,
        allow_manual_accounts: false,
    }
}

fn is_korean_lang(lang: &str) -> bool {
    let normalized = lang.trim().trim_start_matches('-').to_ascii_lowercase();
    normalized == "ko" || normalized.starts_with("ko-") || normalized.starts_with("ko_")
}

#[optimize(size)]
pub fn builtin_templates() -> Vec<BotTemplate> {
    vec![
        BotTemplate {
            id: "test_build_health".to_owned(),
            name_en: "Test & Build Health Check".to_owned(),
            name_ko: "테스트 및 빌드 상태 점검".to_owned(),
            summary_en: "Verify compile health, unit tests, and new compiler or linter warnings in read-only mode.".to_owned(),
            summary_ko: "읽기 전용 모드로 컴파일 상태, 단위 테스트 통과 여부, 신규 경고를 점검합니다.".to_owned(),
            default_permission: BotPermissionMode::ReadOnly,
            default_schedule: cron_schedule("0 9,14,18 * * 1-5", 8, 20),
            default_gate: conservative_gate(20.0, 15.0, 4),
            default_timeout_secs: 900,
            prompt_en: "Operate strictly in read-only mode: do not edit, create, delete, or stage any files, and never print secret values.\n\
1. Detect the repository's primary build and test manifests (e.g., Cargo.toml, package.json, pyproject.toml, build.gradle, Makefile).\n\
2. Run fast, non-mutating compile/typecheck and unit-test verification commands appropriate for this workspace (avoid release builds, package installs, or network mutations).\n\
3. Report a concise summary: overall status (PASS/FAIL), any failing targets or tests with exact file:line locations, new compiler/type warnings, and the minimal root-cause diagnosis.".to_owned(),
            prompt_ko: "반드시 읽기 전용(read-only)으로만 동작하세요: 파일을 수정·생성·삭제하거나 git 상태를 변경하지 말고, 시크릿 원문은 절대 출력하지 마세요.\n\
1. 저장소의 주요 빌드·테스트 매니페스트(Cargo.toml, package.json, pyproject.toml, build.gradle, Makefile 등)를 확인하세요.\n\
2. 패키지 설치나 파일 변경을 유발하지 않는 빠른 타입체크·컴파일 확인 및 핵심 단위 테스트를 실행하세요.\n\
3. 전체 상태(PASS/FAIL), 실패한 타깃·테스트의 정확한 file:line 위치, 신규 컴파일러/린트 경고, 핵심 원인 분석만 간결하게 요약해 보고하세요.".to_owned(),
        },
        BotTemplate {
            id: "git_diff_pr_summary".to_owned(),
            name_en: "Git Diff & PR Summary".to_owned(),
            name_ko: "Git 변경사항 및 PR 요약".to_owned(),
            summary_en: "Summarize branch commits, uncommitted diffs, behavioral risks, and missing test coverage for PR readiness.".to_owned(),
            summary_ko: "현재 브랜치 커밋과 미커밋 diff, 동작 리스크, 누락된 테스트를 PR 관점에서 요약합니다.".to_owned(),
            default_permission: BotPermissionMode::ReadOnly,
            default_schedule: cron_schedule("30 17 * * 1-5", 9, 21),
            default_gate: conservative_gate(15.0, 10.0, 3),
            default_timeout_secs: 600,
            prompt_en: "Operate strictly in read-only mode: do not modify files, do not run destructive git commands, and redact any credential-like strings.\n\
1. Inspect the current git branch, `git status --short`, `git diff --stat`, and recent commits ahead of the default base branch.\n\
2. Group changes by subsystem and summarize user-visible or API behavioral changes.\n\
3. Call out regression risks, edge cases, backwards-compatibility concerns, or modified code paths lacking unit test coverage, followed by a crisp PR description draft.".to_owned(),
            prompt_ko: "반드시 읽기 전용(read-only)으로만 동작하세요: 파일이나 git 상태를 절대 변경하지 말고, 인증 정보나 토큰 문자열은 마스킹하세요.\n\
1. 현재 git 브랜치, `git status --short`, `git diff --stat`, 기본 베이스 브랜치 대비 최근 커밋 내역을 점검하세요.\n\
2. 변경사항을 모듈별로 묶어 사용자 영향 및 API 동작 변화를 요약하세요.\n\
3. 회귀 위험, 엣지 케이스, 하위 호환성 이슈, 단위 테스트가 보강되어야 할 경로를 짚고, 바로 사용할 수 있는 간결한 PR 요약 초안을 작성하세요.".to_owned(),
        },
        BotTemplate {
            id: "docs_drift_check".to_owned(),
            name_en: "Docs & Contract Drift Check".to_owned(),
            name_ko: "문서 및 코드 불일치 점검".to_owned(),
            summary_en: "Detect stale README, CLI flag, API route, or configuration documentation against recent code changes.".to_owned(),
            summary_ko: "최근 코드 변경과 README, CLI 플래그, API 라우트, 설정 문서 간의 불일치를 탐지합니다.".to_owned(),
            default_permission: BotPermissionMode::ReadOnly,
            default_schedule: cron_schedule("0 11 * * 1,3,5", 9, 19),
            default_gate: conservative_gate(20.0, 15.0, 2),
            default_timeout_secs: 600,
            prompt_en: "Operate strictly in read-only mode: do not edit documentation or source files.\n\
1. Review recent commits (`git log -n 15 --stat`) and compare public CLI flags, HTTP/RPC endpoints, environment variables, and configuration defaults in code against README.md, AGENTS.md, DESIGN.md, and docs/.\n\
2. Report only concrete mismatches (renamed or removed flags/routes, changed defaults, undocumented required steps, or broken file references) with exact source and doc `file:line` citations.\n\
3. If documentation matches the implementation cleanly, report `NO_DRIFT` in two lines.".to_owned(),
            prompt_ko: "반드시 읽기 전용(read-only)으로만 동작하세요: 문서나 소스 파일을 직접 수정하지 마세요.\n\
1. 최근 커밋(`git log -n 15 --stat`)을 확인하고, 코드에 정의된 CLI 플래그·HTTP/RPC 엔드포인트·환경변수·기본 설정값을 README.md, AGENTS.md, DESIGN.md, docs/ 문서와 대조하세요.\n\
2. 이름이 바뀌거나 제거된 옵션/라우트, 달라진 기본값, 누락된 필수 설정, 깨진 경로 참조 등 실제 불일치 항목만 코드 및 문서의 정확한 `file:line`과 함께 보고하세요.\n\
3. 문서와 구현이 일치하면 두 줄 이내로 `NO_DRIFT`만 보고하세요.".to_owned(),
        },
        BotTemplate {
            id: "dependency_security_audit".to_owned(),
            name_en: "Dependency & Security Audit".to_owned(),
            name_ko: "의존성 및 보안 취약점 감사".to_owned(),
            summary_en: "Audit lockfiles, auth boundaries, command execution, and secret-handling paths in read-only mode.".to_owned(),
            summary_ko: "읽기 전용 모드로 락파일, 권한 경계, 명령 실행, 시크릿 처리 경로의 보안 위험을 점검합니다.".to_owned(),
            default_permission: BotPermissionMode::ReadOnly,
            default_schedule: cron_schedule("0 10 * * 1", 9, 18),
            default_gate: conservative_gate(25.0, 15.0, 2),
            default_timeout_secs: 900,
            prompt_en: "Operate strictly in read-only mode: never read user home credential stores, never print raw secret values, and do not modify lockfiles or source code.\n\
1. Inspect workspace manifests and lockfiles (Cargo.toml/Cargo.lock, package.json/bun.lock, Gradle/Python manifests) plus recent security-sensitive diffs.\n\
2. Audit for high-signal risks: command/shell injection, path traversal, missing auth/permission checks, permissive file modes on sensitive data, unredacted token logging, or risky/deprecated dependencies.\n\
3. Rank findings by severity (High / Medium / Low) with exact `file:line` evidence and concrete remediation advice. Omit speculative noise.".to_owned(),
            prompt_ko: "반드시 읽기 전용(read-only)으로만 동작하세요: 사용자 홈 디렉터리의 인증 저장소를 읽거나 시크릿 원문을 출력하지 말고, 락파일이나 코드를 수정하지 마세요.\n\
1. 워크스페이스 매니페스트·락파일(Cargo.toml/Cargo.lock, package.json/bun.lock, Gradle/Python 설정 등)과 최근 변경된 보안 민감 경로를 점검하세요.\n\
2. 명령어/쉘 인젝션, 경로 우회(path traversal), 인증·권한 검사 누락, 민감 파일 권한 설정 미흡, 토큰/시크릿 로그 노출, 취약하거나 지원 중단된 의존성 등 실질적인 위험 요소를 감사하세요.\n\
3. 발견 사항을 심각도(High / Medium / Low) 순으로 정확한 `file:line` 근거 및 구체적인 수정 방안과 함께 정리하고, 추측성 항목은 제외하세요.".to_owned(),
        },
        BotTemplate {
            id: "custom_readonly_watch".to_owned(),
            name_en: "Custom Read-Only Watch".to_owned(),
            name_ko: "맞춤형 읽기 전용 워치".to_owned(),
            summary_en: "Flexible read-only repository watch for custom invariants, hotspots, or regression checks.".to_owned(),
            summary_ko: "사용자 정의 불변식, 핵심 모듈 이상 징후, 회귀 여부를 읽기 전용으로 감시하는 기본 템플릿입니다.".to_owned(),
            default_permission: BotPermissionMode::ReadOnly,
            default_schedule: cron_schedule("0 12 * * 1-5", 9, 20),
            default_gate: conservative_gate(20.0, 10.0, 4),
            default_timeout_secs: 600,
            prompt_en: "Operate strictly in read-only mode: do not modify any files or git history, and never expose raw secrets.\n\
Inspect the workspace against the following watch checklist (customize as needed):\n\
- Check recent commits and working tree hotspots for broken invariants, unhandled error paths, or urgent FIXME/TODO regressions.\n\
- Summarize only actionable findings with exact `file:line` references, or report `ALL_CLEAR` if nothing requires attention.".to_owned(),
            prompt_ko: "반드시 읽기 전용(read-only)으로만 동작하세요: 파일이나 git 이력을 변경하지 말고 시크릿 원문을 노출하지 마세요.\n\
다음 감시 체크리스트(필요에 맞게 수정 가능)를 기준으로 워크스페이스를 점검하세요:\n\
- 최근 커밋과 핵심 변경 경로에서 깨진 불변식, 누락된 에러 처리, 긴급 FIXME/TODO 회귀 여부를 확인합니다.\n\
- 조치가 필요한 항목만 정확한 `file:line`과 함께 간결히 요약하고, 특이사항이 없으면 `ALL_CLEAR`로 보고하세요.".to_owned(),
        },
    ]
}

#[allow(dead_code)]
#[optimize(size)]
pub fn find_template(id: &str) -> Option<BotTemplate> {
    let needle = id.trim();
    if needle.is_empty() {
        return None;
    }
    builtin_templates().into_iter().find(|t| t.id == needle)
}

#[allow(dead_code)]
#[optimize(size)]
pub fn instantiate_template(
    template_id: &str,
    cwd: String,
    lang: &str,
) -> Option<CreateBotRequest> {
    let tpl = find_template(template_id)?;
    let ko = is_korean_lang(lang);
    let (name, summary, prompt) = if ko {
        (tpl.name_ko, tpl.summary_ko, tpl.prompt_ko)
    } else {
        (tpl.name_en, tpl.summary_en, tpl.prompt_en)
    };

    Some(CreateBotRequest {
        name,
        description: Some(summary),
        template_id: Some(tpl.id),
        enabled: true,
        provider: None,
        account_id: None,
        model: None,
        cwd: cwd.trim().to_owned(),
        prompt,
        permission_mode: tpl.default_permission,
        schedule: tpl.default_schedule,
        gate: tpl.default_gate,
        timeout_secs: Some(tpl.default_timeout_secs),
        max_output_bytes: Some(DEFAULT_MAX_OUTPUT_BYTES),
        notify_on_success: false,
        notify_on_needs_you: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    const EXPECTED_IDS: [&str; 5] = [
        "test_build_health",
        "git_diff_pr_summary",
        "docs_drift_check",
        "dependency_security_audit",
        "custom_readonly_watch",
    ];

    fn is_valid_5_field_cron_syntax(expr: &str) -> bool {
        let fields: Vec<&str> = expr.split_whitespace().collect();
        if fields.len() != 5 {
            return false;
        }
        let bounds = [(0u32, 59u32), (0, 23), (1, 31), (1, 12), (0, 7)];
        for (field, (min_v, max_v)) in fields.iter().zip(bounds) {
            if field.is_empty() {
                return false;
            }
            for part in field.split(',') {
                let (base, step_ok) = match part.split_once('/') {
                    Some((b, s)) => (b, s.parse::<u32>().is_ok_and(|n| n > 0)),
                    None => (part, true),
                };
                if !step_ok || base.is_empty() {
                    return false;
                }
                if base == "*" {
                    continue;
                }
                if let Some((a, b)) = base.split_once('-') {
                    let (Ok(start), Ok(end)) = (a.parse::<u32>(), b.parse::<u32>()) else {
                        return false;
                    };
                    if start > end || start < min_v || end > max_v {
                        return false;
                    }
                } else {
                    let Ok(val) = base.parse::<u32>() else {
                        return false;
                    };
                    if val < min_v || val > max_v {
                        return false;
                    }
                }
            }
        }
        true
    }

    #[test]
    fn builtin_templates_include_all_five_unique_production_ids() {
        let templates = builtin_templates();
        assert_eq!(templates.len(), 5);

        let ids: Vec<&str> = templates.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, EXPECTED_IDS);

        let unique: HashSet<&str> = ids.iter().copied().collect();
        assert_eq!(unique.len(), 5);

        for id in EXPECTED_IDS {
            let found = find_template(id).expect("template should resolve by id");
            assert_eq!(found.id, id);
            assert!(find_template(&format!("  {id}  ")).is_some());
        }
        assert!(find_template("").is_none());
        assert!(find_template("   ").is_none());
        assert!(find_template("nonexistent_template").is_none());
    }

    #[test]
    fn all_templates_default_to_readonly_valid_cron_and_conservative_gate() {
        for tpl in builtin_templates() {
            assert_eq!(
                tpl.default_permission,
                BotPermissionMode::ReadOnly,
                "template {} must default to ReadOnly",
                tpl.id
            );
            assert!(!tpl.name_en.trim().is_empty());
            assert!(!tpl.name_ko.trim().is_empty());
            assert_ne!(tpl.name_en, tpl.name_ko);
            assert!(!tpl.summary_en.trim().is_empty());
            assert!(!tpl.summary_ko.trim().is_empty());
            assert!(!tpl.prompt_en.trim().is_empty());
            assert!(!tpl.prompt_ko.trim().is_empty());
            assert_ne!(tpl.prompt_en, tpl.prompt_ko);

            let BotScheduleKind::Cron { ref expr } = tpl.default_schedule.schedule else {
                panic!("template {} must have a default Cron schedule", tpl.id);
            };
            assert!(
                is_valid_5_field_cron_syntax(expr),
                "invalid 5-field cron '{}' on template {}",
                expr,
                tpl.id
            );
            assert_eq!(tpl.default_schedule.timezone, "local");
            assert!(tpl.default_schedule.catch_up_missed);

            let hours = tpl
                .default_schedule
                .active_hours
                .expect("template should define active_hours");
            let hour_field = expr.split_whitespace().nth(1).unwrap();
            for h_part in hour_field.split(',') {
                if let Ok(h) = h_part.parse::<u8>() {
                    assert!(
                        hours.contains_hour(h),
                        "scheduled hour {h} must fall within active_hours {:?} for {}",
                        hours,
                        tpl.id
                    );
                }
            }

            assert!(tpl.default_gate.max_quota_age_secs <= DEFAULT_MAX_QUOTA_AGE_SECS);
            assert!(tpl.default_gate.min_surplus_pct >= 15.0);
            assert!(tpl.default_gate.safety_margin_pct >= 10.0);
            assert!(tpl.default_gate.require_5h_headroom_pct >= 10.0);
            assert!(tpl.default_gate.max_runs_per_day >= 1 && tpl.default_gate.max_runs_per_day <= 6);
            assert!(!tpl.default_gate.allow_manual_accounts);
        }
    }

    #[test]
    fn instantiate_template_supports_en_and_ko_and_preserves_safety_defaults() {
        for id in EXPECTED_IDS {
            let tpl = find_template(id).unwrap();

            let req_en = instantiate_template(id, " /tmp/demo-repo ".to_owned(), "en")
                .expect("en instantiation must succeed");
            assert_eq!(req_en.template_id.as_deref(), Some(id));
            assert_eq!(req_en.name, tpl.name_en);
            assert_eq!(req_en.description.as_deref(), Some(tpl.summary_en.as_str()));
            assert_eq!(req_en.prompt, tpl.prompt_en);
            assert_eq!(req_en.cwd, "/tmp/demo-repo");
            assert_eq!(req_en.permission_mode, BotPermissionMode::ReadOnly);
            assert!(req_en.enabled);
            assert!(!req_en.notify_on_success);
            assert!(req_en.notify_on_needs_you);
            assert_eq!(req_en.schedule, tpl.default_schedule);
            assert_eq!(req_en.gate, tpl.default_gate);

            for ko_tag in ["ko", "ko-KR", "KO_kr", "--ko"] {
                let req_ko = instantiate_template(id, "/tmp/demo-repo".to_owned(), ko_tag)
                    .expect("ko instantiation must succeed");
                assert_eq!(req_ko.template_id.as_deref(), Some(id));
                assert_eq!(req_ko.name, tpl.name_ko);
                assert_eq!(req_ko.description.as_deref(), Some(tpl.summary_ko.as_str()));
                assert_eq!(req_ko.prompt, tpl.prompt_ko);
                assert_eq!(req_ko.permission_mode, BotPermissionMode::ReadOnly);
            }
        }

        assert!(instantiate_template("unknown_id", "/tmp/demo".to_owned(), "en").is_none());
    }
}
