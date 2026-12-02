#!/usr/bin/env bash
# Delete the lab cluster. Entra objects stay; remove them with `cd lab/tofu && tofu destroy`.
set -euo pipefail
kind delete cluster --name botabot-lab
