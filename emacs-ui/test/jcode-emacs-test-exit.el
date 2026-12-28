;;; jcode-emacs-test-exit.el --- exit cleanup / disconnect status ERT tests -*- lexical-binding: t; -*-

;;; Commentary:

;; Regression coverage for #7: exit cleanup (`kill-emacs-hook') must not
;; print `jcode-emacs: disconnected', while normal disconnect paths
;; (transport stop and bridge process exit) must keep reporting it.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'jcode-emacs)
(require 'jcode-emacs-test-helpers)

(defun jcode-emacs-test-exit--capture-messages (fn)
  "Call FN with `message' captured and return captured strings oldest first."
  (let (messages)
    (cl-letf (((symbol-function 'message)
               (lambda (fmt &rest args)
                 (push (apply #'format fmt args) messages))))
      (funcall fn))
    (nreverse messages)))

(defun jcode-emacs-test-exit--connect-fake ()
  "Connect through the fake bridge; return (CONN SCRIPT BUFFER)."
  (let* ((script (jcode-emacs-test--write-fake-bridge))
         (jcode-emacs-jcode-command script)
         (jcode-emacs--last-status nil)
         (buf (generate-new-buffer " *jcode-emacs-test-exit*"))
         (conn nil))
    (with-current-buffer buf
      (jcode-emacs))
    (setq conn jcode-emacs--connection)
    (should conn)
    (should (jcode-emacs-test--wait-until
             (lambda () (eq (jcode-emacs--connection-status conn) 'ready))
             5))
    (list conn script buf)))

(defun jcode-emacs-test-exit--drop (conn script buf)
  "Best-effort cleanup for CONN SCRIPT BUF."
  (when (and conn (processp (jcode-emacs--connection-process conn)))
    (ignore-errors (delete-process (jcode-emacs--connection-process conn))))
  (when (buffer-live-p buf)
    (let ((kill-buffer-hook nil))
      (kill-buffer buf)))
  (when (and script (file-exists-p script))
    (ignore-errors (delete-file script)))
  (setq jcode-emacs--connection nil))

(ert-deftest jcode-emacs-test-exit-cleanup-silences-disconnected ()
  "kill-emacs cleanup stops the bridge without printing disconnected."
  (let* ((state (jcode-emacs-test-exit--connect-fake))
         (conn (nth 0 state))
         (script (nth 1 state))
         (buf (nth 2 state))
         (messages nil))
    (unwind-protect
        (progn
          (setq messages
                (jcode-emacs-test-exit--capture-messages
                 (lambda ()
                   (with-current-buffer buf
                     (jcode-emacs--kill-emacs-cleanup))
                   ;; Let any late sentinel run while callback is still nil.
                   (accept-process-output nil 0.1))))
          (should (null jcode-emacs--connection))
          (should (eq (jcode-emacs--connection-status conn) 'disconnected))
          (should-not (cl-some (lambda (m)
                                 (string-match-p "disconnected" m))
                               messages))
          (should (null (jcode-emacs--connection-status-callback conn))))
      (jcode-emacs-test-exit--drop conn script buf))))

(ert-deftest jcode-emacs-test-normal-disconnect-still-messages ()
  "Explicit transport stop still prints `jcode-emacs: disconnected'."
  (let* ((state (jcode-emacs-test-exit--connect-fake))
         (conn (nth 0 state))
         (script (nth 1 state))
         (buf (nth 2 state))
         (messages nil))
    (unwind-protect
        (progn
          (setq messages
                (jcode-emacs-test-exit--capture-messages
                 (lambda ()
                   (jcode-emacs-transport-stop conn))))
          (should (cl-some (lambda (m)
                             (string-match-p "jcode-emacs: disconnected" m))
                           messages)))
      (jcode-emacs-test-exit--drop conn script buf))))

(ert-deftest jcode-emacs-test-bridge-exit-still-messages ()
  "Bridge process exit still reports `jcode-emacs: disconnected'."
  (let* ((state (jcode-emacs-test-exit--connect-fake))
         (conn (nth 0 state))
         (script (nth 1 state))
         (buf (nth 2 state))
         (messages nil))
    (unwind-protect
        (let ((proc (jcode-emacs--connection-process conn)))
          (should (process-live-p proc))
          (setq messages
                (jcode-emacs-test-exit--capture-messages
                 (lambda ()
                   (process-send-eof proc)
                   (should (jcode-emacs-test--wait-until
                            (lambda ()
                              (memq (jcode-emacs--connection-status conn)
                                    '(disconnected error)))
                            5)))))
          (should (eq (jcode-emacs--connection-status conn) 'disconnected))
          (should (cl-some (lambda (m)
                             (string-match-p "jcode-emacs: disconnected" m))
                           messages)))
      (jcode-emacs-test-exit--drop conn script buf))))

(provide 'jcode-emacs-test-exit)

;;; jcode-emacs-test-exit.el ends here
