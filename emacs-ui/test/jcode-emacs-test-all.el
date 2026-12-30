;;; jcode-emacs-test-all.el --- load all ERT test files -*- lexical-binding: t; -*-

;;; Commentary:

;; Loaded by `make test' after ert.  Loads every test file from this
;; directory so `ert-run-tests-batch-and-exit' runs the whole suite.

;;; Code:

(require 'ert)

(let ((dir (file-name-directory (or load-file-name buffer-file-name))))
  (add-to-list 'load-path dir)
  (dolist (file '("jcode-emacs-test-helpers"
                  "jcode-emacs-test-protocol"
                  "jcode-emacs-test-transport"
                  "jcode-emacs-test-entry"
                  "jcode-emacs-test-m1-helpers"
                  "jcode-emacs-test-render"
                  "jcode-emacs-test-input"
                  "jcode-emacs-test-tools"
                  "jcode-emacs-test-m3"
                  "jcode-emacs-test-m4"
                  "jcode-emacs-test-exit"
                  "jcode-emacs-test-working-dir"
                  "jcode-emacs-test-input-window"
                  "jcode-emacs-test-ui"
                  "jcode-emacs-test-side-window"
                  "jcode-emacs-test-side-window-treemacs"
                  "jcode-emacs-test-restore-layout"
                  "jcode-emacs-test-models"
                  "jcode-emacs-test-info"
                  "jcode-emacs-test-auto-info"
                  "jcode-emacs-test-faces"
                  "jcode-emacs-test-folds"
                  "jcode-emacs-test-fold-affordances"
                  "jcode-emacs-test-history-tools"
                  "jcode-emacs-test-tool-preview"
                  "jcode-emacs-test-header-split"
                  "jcode-emacs-test-input-commands"
                  "jcode-emacs-test-follow"
                  "jcode-emacs-test-single-session"))
    (load (expand-file-name file dir) nil 'nomessage)))

(provide 'jcode-emacs-test-all)

;;; jcode-emacs-test-all.el ends here
