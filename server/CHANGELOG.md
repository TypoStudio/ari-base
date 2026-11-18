# 단독버전 변경 내역 / Standalone changelog

버전마다 `## <버전>` 하나, 그 아래 `### ko` 와 `### en`. 최신 버전이 위에 온다. `build-package.sh` 가 이 파일에서 최근 몇 개
버전을 manifest 의 `notes` 에 넣고, 앱은 그대로 글자로 보여 준다. 사용자에게 보이는 글이므로 쓰는 사람의 말로 적는다.

## 0.1.2

### ko
- 에이전트 설치 안내에 그 밖에 지원하는 에이전트를 CLI 에이전트와 로컬 LLM 서버로 나눠 설명과 공식 링크를 함께 적었습니다.
- 이전 버전에서 쓰던 컴퓨터에도 에이전트 설치 안내가 생기거나 새 내용으로 바뀝니다. 문서관리에서 "에이전트 설치"로 찾을 수 있습니다. 직접 고친 안내는 그대로 두고, 지운 안내는 다시 만들지 않습니다.

### en
- The agent install guide now lists the other supported agents, split into CLI agents and local LLM servers, each with a short description and an official link.
- Computers that used an earlier version now also get the agent install guide, or the new version of it. Search for "에이전트 설치" in Documents to find it. A guide you edited is left as it is, and one you deleted is not added again.

## 0.1.1

### ko
- Windows 에서 Microsoft Visual C++ 재배포 가능 패키지(x64)가 없어 처음 시작이 알 수 없는 오류로 실패하던 문제를 고쳤습니다. 없으면 앱이 Microsoft 공식 설치 파일로 설치합니다. Windows 가 관리자 권한을 한 번 묻습니다.
- 시작할 때 데이터베이스 실행, 데이터 초기화, 초기 데이터 추가처럼 지금 무엇을 하는지 단계별로 보여 줍니다. 새 버전의 앱에서 보입니다.
- AI 에이전트 설정에 에이전트 설치 안내를 넣었습니다.

### en
- On Windows without the Microsoft Visual C++ Redistributable (x64), the first start failed with an unclear error. If it is missing, the app now installs it with Microsoft's official installer. Windows asks for administrator permission once.
- Starting now shows what it is doing, step by step: starting the database, setting up the data, adding the starting data, and so on. You see this in the next version of the app.
- The AI agent settings now link to a guide for installing agents.

## 0.1.0

### ko
첫 번째 버전입니다.
- 서버를 따로 두지 않고 이 컴퓨터에서 혼자 이슈트래커를 쓸 수 있습니다.
- 이슈, 문서, 첨부파일은 이 컴퓨터에만 저장됩니다.
- 가입이나 로그인 없이 이름과 조직 이름만 입력하면 시작합니다.
- AI 에이전트를 빼면 인터넷에 연결되어 있지 않아도 모두 쓸 수 있습니다.

### en
The first release.
- Use the issue tracker on your own on this computer, with no server to run.
- Issues, documents and attachments are stored only on this computer.
- No sign-up or login: enter your name and an organization name to begin.
- Apart from AI agents, everything works without an internet connection.
