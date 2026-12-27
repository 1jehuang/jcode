;;; jcode-emacs-test-transport.el --- framing & fixture ERT tests -*- lexical-binding: t; -*-

;;; Commentary:

;; Covers NDJSON framing edge cases (half lines, coalesced frames,
;; >256 KiB lines), the fixture loader, and the Unix socket path helper.

;;; Code:

(require 'ert)
(require 'jcode-emacs)
(require 'jcode-emacs-test-helpers)

(defconst jcode-emacs-test--fixtures-dir
  (expand-file-name "fixtures/bridge-v1"
                    (file-name-directory (or load-file-name buffer-file-name "")))
  "Directory holding bridge v1 NDJSON fixtures.")

(ert-deftest jcode-emacs-test-framing-half-line ()
  "A partial line is buffered until its newline arrives."
  (let* ((state (jcode-emacs-test--new-state))
         (conn (jcode-emacs-test--state-conn state))
         (line "{\"v\":1,\"ev\":\"text_delta\",\"session_id\":\"s\",\"text\":\"hello\"}")
         (cut (/ (length line) 2)))
    (jcode-emacs-transport-feed conn (substring line 0 cut))
    (should-not (jcode-emacs-test--events state))
    (jcode-emacs-transport-feed conn (concat (substring line cut) "\n"))
    (let ((events (jcode-emacs-test--events state)))
      (should (= (length events) 1))
      (should (equal (car (car events)) "text_delta"))
      (should (equal (gethash "text" (cdr (car events))) "hello")))))

(ert-deftest jcode-emacs-test-framing-coalesced ()
  "Multiple frames in one chunk are dispatched in order."
  (let* ((state (jcode-emacs-test--new-state))
         (conn (jcode-emacs-test--state-conn state)))
    (jcode-emacs-transport-feed
     conn
     (concat "{\"v\":1,\"ev\":\"session_status\",\"session_id\":\"s\",\"status\":\"idle\"}\n"
             "{\"v\":1,\"ev\":\"session_status\",\"session_id\":\"s\",\"status\":\"busy\"}\n"))
    (let ((events (jcode-emacs-test--events state)))
      (should (= (length events) 2))
      (should (equal (gethash "status" (cdr (nth 0 events))) "idle"))
      (should (equal (gethash "status" (cdr (nth 1 events))) "busy")))))

(ert-deftest jcode-emacs-test-framing-huge-line ()
  "A >256 KiB frame split across many chunks is reassembled intact."
  (let* ((state (jcode-emacs-test--new-state))
         (conn (jcode-emacs-test--state-conn state))
         (big (make-string 300000 ?x))
         (line (concat "{\"v\":1,\"ev\":\"text_delta\",\"session_id\":\"s\",\"text\":\""
                       big "\"}"))
         (len (length line))
         (i 0)
         (chunk-size 65536))
    (should (> len (* 256 1024)))
    (while (< i len)
      (let* ((end (min (+ i chunk-size) len))
             (chunk (substring line i end)))
        (when (= end len)
          (setq chunk (concat chunk "\n")))
        (jcode-emacs-transport-feed conn chunk)
        (setq i end)))
    (let* ((events (jcode-emacs-test--events state))
           (frame (cdr (car events))))
      (should (= (length events) 1))
      (should (equal (car (car events)) "text_delta"))
      (should (= (length (gethash "text" frame)) 300000))
      (should (equal (gethash "text" frame) big))
      (should (string-empty-p (jcode-emacs--connection-read-buffer conn))))))

(ert-deftest jcode-emacs-test-fixture-loader-legacy ()
  "The fixture loader replays docs/fixtures/bridge-v1/legacy.ndjson."
  (let* ((state (jcode-emacs-test--new-state))
         (path (expand-file-name "legacy.ndjson" jcode-emacs-test--fixtures-dir)))
    (jcode-emacs-test--feed-file state path)
    (let ((events (jcode-emacs-test--events state)))
      (should (= (length events) 2))
      (should (equal (car (nth 0 events)) "tool_done"))
      (should (equal (gethash "output" (cdr (nth 0 events)))
                     "first line\nsecond line"))
      (should (equal (car (nth 1 events)) "token_usage"))
      (should (= (gethash "input" (cdr (nth 1 events))) 10)))))

(ert-deftest jcode-emacs-test-fixture-loader-named ()
  "The fixture loader replays docs/fixtures/bridge-v1/named.ndjson."
  (let* ((state (jcode-emacs-test--new-state))
         (path (expand-file-name "named.ndjson" jcode-emacs-test--fixtures-dir)))
    (jcode-emacs-test--feed-file state path)
    (let* ((events (jcode-emacs-test--events state))
           (usage (cdr (nth 1 events))))
      (should (= (length events) 2))
      (should (equal (car (nth 1 events)) "token_usage"))
      (should (= (gethash "input_tokens" usage) 10))
      (should (= (gethash "output_tokens" usage) 3)))))

(ert-deftest jcode-emacs-test-socket-path-precedence ()
  "API socket path follows JCODE_API_SOCKET > JCODE_RUNTIME_DIR > XDG_RUNTIME_DIR."
  (let ((saved (mapcar (lambda (name) (cons name (getenv name)))
                       '("JCODE_API_SOCKET" "JCODE_RUNTIME_DIR" "XDG_RUNTIME_DIR"
                         "TMPDIR"))))
    (unwind-protect
        (progn
          (setenv "JCODE_API_SOCKET" "/tmp/explicit.sock")
          (setenv "JCODE_RUNTIME_DIR" "/tmp/rt")
          (setenv "XDG_RUNTIME_DIR" "/tmp/xdg")
          (setenv "TMPDIR" "/tmp/tmpdir")
          (should (equal (jcode-emacs-transport--api-socket-path) "/tmp/explicit.sock"))
          (setenv "JCODE_API_SOCKET" nil)
          (should (equal (jcode-emacs-transport--api-socket-path) "/tmp/rt/jcode-api.sock"))
          (setenv "JCODE_RUNTIME_DIR" nil)
          (should (equal (jcode-emacs-transport--api-socket-path) "/tmp/xdg/jcode-api.sock"))
          (setenv "XDG_RUNTIME_DIR" nil)
          (should (equal (jcode-emacs-transport--api-socket-path)
                         "/tmp/tmpdir/jcode-api.sock"))
          (setenv "TMPDIR" nil)
          (should (equal (jcode-emacs-transport--api-socket-path)
                         (expand-file-name "jcode-api.sock"
                                           temporary-file-directory))))
      (dolist (pair saved)
        (setenv (car pair) (cdr pair))))))

(provide 'jcode-emacs-test-transport)

;;; jcode-emacs-test-transport.el ends here
