EMACS ?= emacs
EMACS_ARGS ?= -Q -batch -L . -L lisp -L test

.PHONY: test

test:
	$(EMACS) $(EMACS_ARGS) -l ert -l jcode-emacs-test-all \
		-f ert-run-tests-batch-and-exit
