"""Harbor agent definitions for the preinstalled, isolated benchmark worker."""

import asyncio
import json

from harbor.agents.base import BaseAgent
from harbor.models.agent.context import AgentContext

from accounting import client_events
from fixture import BASE, MODEL, MODEL_INFO, PROMPT
from worker import IMAGE, Worker, endpoint, requests

TOOLS = ('read', 'bash', 'edit', 'write')
LOCAL = TOOLS + ('ls', 'find', 'grep')
CODEX = '/opt/node_modules/@openai/codex-linux-x64/vendor/x86_64-unknown-linux-musl/bin/codex'
PI = '/opt/node_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js'


class Installed(BaseAgent):
    """Use a dedicated measured worker for the answer-only fixture."""

    client_version: str

    def version(self):
        return self.client_version

    async def setup(self, environment):
        if self.model_name != MODEL or self.mcp_servers or self.skills_dir or self._extra_env:
            raise ValueError('This fixture accepts only the pinned model and clean settings')
        config = getattr(environment, 'task_env_config', None)
        if not config or config.network_mode != 'no-network' or config.docker_image != IMAGE:
            raise ValueError('A dedicated offline grader is required')

    def measure(self, command):
        with endpoint() as server:
            worker = Worker(server, self.settings())
            result = worker.execute(command)
            records = requests(server)
        return result, worker.metrics, worker.samples, records

    async def run(self, instruction, environment, context: AgentContext):
        if instruction.strip() != PROMPT:
            raise ValueError('Only the synthetic arithmetic fixture is supported')
        command = self.command(PROMPT)
        result, metrics, samples, records = await asyncio.to_thread(self.measure, command)
        self.logs_dir.mkdir(parents=True, exist_ok=True)
        (self.logs_dir / 'events.jsonl').write_text(result.stdout)
        (self.logs_dir / 'stderr.txt').write_text(result.stderr)
        (self.logs_dir / 'argv.json').write_text(json.dumps(command) + '\n')
        if result.return_code:
            answer, usage = None, (None, None, None)
        else:
            answer, usage = client_events(self.name(), result.stdout)
        context.n_input_tokens, context.n_output_tokens, context.n_cache_tokens = usage
        context.metadata = dict(arm=self.name(), version=self.version(), answer=answer,
                                metrics=metrics, samples=samples, records=records)
        path = self.logs_dir / 'answer.txt'
        path.write_text(answer or '')
        await environment.upload_file(path, '/tmp/answer.txt')

    def settings(self):
        return {}


class Sawyer(Installed):
    client_version = '0.2.1'
    tools = LOCAL

    @staticmethod
    def name():
        return 'sawyer'

    def command(self, instruction):
        return ['/opt/sawyer', '--mode', 'json',
                '--model', MODEL, '--thinking', 'medium', '--no-skills', '--no-context-files',
                '--no-session', '--no-code-mode', '--tools', ','.join(self.tools), instruction]


class Minimal(Sawyer):
    tools = TOOLS

    @staticmethod
    def name():
        return 'sawyer-minimal'


class Pi(Installed):
    client_version = '1.11.0'

    @staticmethod
    def name():
        return 'pi'

    def settings(self, limits=None):
        model = {k: v for k, v in MODEL_INFO.items() if k not in ('provider', 'baseUrl', 'api')}
        if limits:
            model.update(limits)
        provider = dict(baseUrl=BASE + '/v1', api='openai-responses', apiKey='fixture', models=[model])
        return {'pi/models.json': json.dumps({'providers': {'fixture': provider}})}

    def command(self, instruction):
        return ['/opt/node_modules/node-linux-x64/bin/node', PI, '--mode', 'json', '--provider', 'fixture',
                '--agent-dir', '/home/ubuntu/pi', '--model', MODEL, '--thinking', 'medium', '--no-session',
                '--no-extensions', '--no-mcp', '--no-skills', '--no-context-files', '-p', '--', instruction]


class Codex(Installed):
    client_version = '0.180.0'

    @staticmethod
    def name():
        return 'codex'

    def settings(self):
        return {'.codex/config.toml': f'''model_provider = "fixture"
model_reasoning_effort = "medium"
check_for_update_on_startup = false
web_search = "disabled"
[model_providers.fixture]
name = "fixture"
base_url = "{BASE}/v1"
wire_api = "responses"
requires_openai_auth = false
supports_websockets = false
'''}

    def command(self, instruction):
        return [CODEX, 'exec', '--skip-git-repo-check', '--ephemeral', '--json', '--no-subagents',
                '--model', MODEL, '--', instruction]


AGENTS = {agent.name(): agent for agent in (Sawyer, Minimal, Pi, Codex)}
