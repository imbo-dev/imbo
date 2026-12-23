# Examples

Small programs that hand work to a coding agent through Imbo. Each is one
folder to run and to copy from, with nothing to install but Node 20 or
Python 3.9. [docs/programs.md](../docs/programs.md) has the whole API.

| | What it does | Shows |
| --- | --- | --- |
| [error-monitor](error-monitor) | An error in a running program gets its cause found in the code | The same error once, waiting for a result |
| [github-issues](github-issues) | A new issue gets a first answer, posted once you said yes on your phone | Asking first, checking signed callbacks |
| [web-button](web-button) | A button in your web app has an agent look into a ticket | A result in the shape your page needs, keeping the key on the server |

## Before the first one

1. [Install Imbo](../README.md#install) on the computer that will do the
   work, and connect Claude Code when it asks.
2. To answer a job's questions, sign in with the same email on your phone, in
   the web app or in the desktop app.
3. Get the examples and open Claude Code in them once. Say yes when it asks
   whether you trust the folder, and leave with `/exit`. That covers all
   three.

   ```sh
   git clone https://github.com/imbo-dev/imbo
   cd imbo/examples
   claude
   ```
