;;; jcode-emacs-test-entry.el --- entry command ERT tests -*- lexical-binding: t; -*-

;;; Commentary:

;; Covers `jcode-emacs' platform/executable validation, end-to-end
;; handshake against a fake `api-bridge --stdio' shim, stderr routing to
;; `*jcode-emacs-log*', and process cleanup on buffer kill.

;;; Code:

(require 'ert)
(require 'jcode-emacs)
(require 'jcode-emacs-test-helpers)

(ert-deftest jcode-emacs-test-entry-missing-executable ()
  "`jcode-emacs' signals user-error when the jcode binary is missing."
  (let ((jcode-emacs-jcode-command "/nonexistent/path/to/jcode")
        (jcode-emacs--connection nil))
    (let ((err (should-error (jcode-emacs) :type 'user-error)))
      (should (string-match-p "jcode executable not found" (error-message-string err))))))

(ert-deftest jcode-emacs-test-entry-windows-rejected ()
  "`jcode-emacs--check-platform' rejects Windows with user-error."
  (let ((system-type 'windows-nt))
    (let ((err (should-error (jcode-emacs--check-platform) :type 'user-error)))
      (should (string-match-p "Windows" (error-message-string err))))))

(ert-deftest jcode-emacs-test-entry-hello-and-cleanup ()
  "End-to-end: connect to a fake bridge, report hello_ok, clean up on kill."
  (let* ((script (jcode-emacs-test--write-fake-bridge))
         (jcode-emacs-jcode-command script)
         (jcode-emacs--connection nil)
         (jcode-emacs--last-status nil)
         (buf (generate-new-buffer " *jcode-emacs-test-entry*"))
         (conn nil)
         (proc nil))
    (unwind-protect
        (progn
          (with-current-buffer buf
            (jcode-emacs))
          (setq conn jcode-emacs--connection)
          (should conn)
          (should (jcode-emacs-test--wait-until
                   (lambda () (eq (jcode-emacs--connection-status conn) 'ready))
                   5))
          (setq proc (jcode-emacs--connection-process conn))
          (should proc)
          (should (process-live-p proc))
          (should (equal (jcode-emacs--connection-server-version conn) "jcode/fake-0.1"))
          (should (member "tool_output_delta"
                          (jcode-emacs--connection-capabilities conn)))
          (should (string-match-p "jcode/fake-0.1"
                                  (or jcode-emacs--last-status "")))
          (should (string-match-p "sessions"
                                  (or jcode-emacs--last-status "")))
          ;; stderr goes to the log buffer, not to the user's buffer.
          (should (jcode-emacs-test--wait-until
                   (lambda ()
                     (with-current-buffer (get-buffer-create jcode-emacs-log-buffer-name)
                       (string-match-p "fake-stderr" (buffer-string))))
                   3))
          (should (equal (with-current-buffer buf (buffer-string)) ""))
          ;; Killing the owning buffer stops the bridge process.
          (kill-buffer buf)
          (setq buf nil)
          (should-not (process-live-p proc)))
      (when (and (processp proc) (process-live-p proc))
        (ignore-errors (delete-process proc)))
      (when (buffer-live-p buf)
        (kill-buffer buf))
      (setq jcode-emacs--connection nil))))

(provide 'jcode-emacs-test-entry)

;;; jcode-emacs-test-entry.el ends here
