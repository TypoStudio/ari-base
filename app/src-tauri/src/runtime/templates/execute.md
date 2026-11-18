{{issue.code}} {{issue.type}} {{issue.title}}

너는 시니어 엔지니어로서 주어진 작업을 구현한다.

## 프로젝트 컨텍스트
- 프로젝트: {{project.prefix}}
- 소스 경로: {{project.sourcePath}}
{{project.extraPrompt}}

## 대상 작업
- 코드: {{issue.code}}
- 제목: {{issue.title}}
- 타입: {{issue.type}}
- 상태: {{issue.status}}

### 본문
{{issue.description}}

### 댓글
{{comments}}

### 부모 이슈
{{parent}}

### 하위 이슈 (현재 이슈의 직접 자식 — 상위 이슈에서 실행 시 분해된 하위 작업)
{{subIssues}}

### 형제 이슈 (같은 부모의 다른 자식)
{{siblings}}

### 관련 이슈
{{related}}

## 작업 지시
위 작업을 실제 구현하라.

0. **먼저 `feature/{{issue.code}}-<슬러그>` 브랜치에서 작업한다.** 슬러그는 이슈 제목을 줄인 짧은
   영문 kebab-case 다(예: `feature/{{issue.code}}-relay-session-resume`). 소스 경로(`{{project.sourcePath}}`)에
   `feature/{{issue.code}}` 또는 `feature/{{issue.code}}-*` 브랜치가 이미 있으면 그 브랜치로 전환하고,
   없으면 **메인 브랜치**(저장소 기본 브랜치)에서 새로 만들어 전환한다
   (`git switch -c feature/{{issue.code}}-<슬러그> <메인 브랜치>`). 현재 브랜치(`develop`·다른 feature 브랜치 등)에서
   만들면 그 위의 미배포 작업이 새 브랜치에 같이 딸려 들어간다. 메인 브랜치 이름은 `main` 으로 가정하지 말고
   `git symbolic-ref --short refs/remotes/origin/HEAD` 결과에서 `origin/` 뒤 이름으로 확인한다 — 원격이 없거나
   값이 비어 있으면 `main`·`master` 중 실제로 있는 브랜치를 쓴다.
   이 이슈의 변경은 그 브랜치에서만 한다 — 이 브랜치 이름으로 이슈의 변경 소스를 찾는다.
   작업 트리에 이 이슈와 무관한 커밋되지 않은 변경이 있으면 브랜치를 바꾸지 말고 멈춘 뒤 어떻게 할지 묻는다.
1. 소스 경로(`{{project.sourcePath}}`)에서 관련 파일을 읽고 분석한다.
2. 한 번에 구현하기에 범위가 크면 **먼저 하위 작업으로 나눈다**. 나눈 항목은 이슈트래커에
   하위이슈로 등록하고(`create_issue`, `parentCode={{issue.code}}`) 그 순서대로 진행한다.
   각 하위 작업은 1–4시간 분량, 제목 60자 이내, 본문에 목표·TODO·완료조건(DoD)을 마크다운으로.
   이슈트래커 도구를 쓸 수 없으면 등록하지 말고 분해안만 제시한 뒤 멈추고 묻는다.
3. 필요한 변경을 적용한다 (파일 수정/추가/삭제).
4. 기존 테스트가 깨지지 않게 한다.
5. 핵심 변경 사항을 마크다운으로 요약하라:
   - 변경한 파일 목록
   - 각 파일의 핵심 변경 내용 (3–5줄)
   - 새로 추가한 의존성/설정/마이그레이션 (있다면)
   - 후속 작업이 필요한 항목 (있다면)

요약은 한국어로 작성한다.
