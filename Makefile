# Edit loop: quick.  Rust: gate-small (what the change reaches, tools/lib/impact.py), gate-full.
# Lisp: check-MODULE (one package or library), check (all).
#
# The check targets run bundled Lisp packages' ERT suites on a prebuilt host, with
# the targets and variables of GNU's test/Makefile.in.  GNU's own suites run under
# test/gnu/.
PYTHON ?= python3
BASE ?=
GATE_ARGS ?= $(if $(ROMACS_GNU_ORACLE),--oracle $(ROMACS_GNU_ORACLE))
MODULE ?=
SELECTOR ?=
TEST_FILES ?=
EMACS_TEST_TIMEOUT ?=
JOBS ?=
export MODULE SELECTOR TEST_FILES EMACS_TEST_TIMEOUT JOBS

.PHONY: quick gate-small gate-full check check-expensive check-all check-list check-runner

gate-small:
	$(PYTHON) tools/gate $(GATE_ARGS) changed $(BASE)

quick:
	$(PYTHON) tools/dev-check --quick $(if $(BASE),--trunk $(BASE))

gate-full:
	$(PYTHON) tools/gate $(GATE_ARGS) full

check:
	$(PYTHON) tools/test-ert

check-expensive:
	$(PYTHON) tools/test-ert --selector '(not (tag :unstable))'

check-all:
	$(PYTHON) tools/test-ert --selector t

check-list:
	$(PYTHON) tools/test-ert --list

check-runner:
	$(PYTHON) -m unittest discover -s tools/tests -p test_module_ert.py

check-%:
	$(PYTHON) tools/test-ert --module $*
