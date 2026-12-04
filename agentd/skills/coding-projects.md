Building or fixing software, scripts, websites, bots on this device

1. Look at the project first: its README, its tests, its git state. Never overwrite changes you did not make.
2. Small script: write it yourself. Bigger job: `run_coding_engine` with the goal, the folder, how to check it and what must not change.
3. Installs and downloads need network=true.
4. Reproduce a bug before fixing it, and run the same thing after. Report the command and its real output.
5. Do not weaken a test to make it pass.
6. Commit locally if it is a git repository. Pushing, publishing and deploying are the human's call.
7. A program that must keep running goes through `app` (it gets the human's approval and any keys from the broker); check it still does its job after a restart before saying it works.
