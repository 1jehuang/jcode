;;; jcode-emacs-test-protocol.el --- protocol layer ERT tests -*- lexical-binding: t; -*-

;;; Commentary:

;; Covers hello construction, hello_ok parsing, reply_to correlation,
;; unknown event skipping, version rejection, malformed frames, and
;; request timeouts.

;;; Code:

(require 'ert)
(require 'jcode-emacs)
(require 'jcode-emacs-test-helpers)

(ert-deftest jcode-emacs-test-hello-frame-fields ()
  "The hello frame carries v/id/req, client, min/max version and opt-in."
  (let ((state (jcode-emacs-test--new-state)))
    (jcode-emacs-protocol-hello (jcode-emacs-test--state-conn state))
    (let* ((raw (car (jcode-emacs-test--state-sent state)))
           (frames (jcode-emacs-test--sent-frames state))
           (frame (car frames)))
      (should (string-match-p "\"supports_tool_output_delta\":true" raw))
      (should (string-match-p "\"client\":\"jcode-emacs/0.1.0\"" raw))
      (should (equal (gethash "v" frame) 1))
      (should (equal (gethash "id" frame) 1))
      (should (equal (gethash "req" frame) "hello"))
      (should (equal (gethash "min_version" frame) 1))
      (should (equal (gethash "max_version" frame) 1))
      (should (equal (gethash "client" frame) "jcode-emacs/0.1.0"))
      (should (eq (gethash "supports_tool_output_delta" frame) t))
      (should (equal (jcode-emacs-protocol-hello-frame 7)
                     '(("v" . 1) ("id" . 7) ("req" . "hello")
                       ("min_version" . 1) ("max_version" . 1)
                       ("client" . "jcode-emacs/0.1.0")
                       ("supports_tool_output_delta" . t)))))))

(ert-deftest jcode-emacs-test-hello-ok-parsed ()
  "hello_ok updates server version and capabilities and resolves reply_to."
  (let* ((state (jcode-emacs-test--new-state))
         (conn (jcode-emacs-test--state-conn state))
         (callback-frame nil))
    (jcode-emacs-protocol-hello conn (lambda (frame) (setq callback-frame frame)))
    (jcode-emacs-test--feed-line
     state
     "{\"v\":1,\"reply_to\":1,\"ev\":\"hello_ok\",\"version\":1,\"server\":\"jcode/0.55.1\",\"capabilities\":[\"sessions\",\"streaming\",\"tool_output_delta\"]}")
    (should (eq (jcode-emacs--connection-status conn) 'ready))
    (should (equal (jcode-emacs--connection-server-version conn) "jcode/0.55.1"))
    (should (equal (jcode-emacs--connection-capabilities conn)
                   '("sessions" "streaming" "tool_output_delta")))
    (should (jcode-emacs-protocol-capability-p conn "streaming"))
    (should-not (jcode-emacs-protocol-capability-p conn "permissions"))
    (should callback-frame)
    (should (equal (gethash "ev" callback-frame) "hello_ok"))
    (should (= (hash-table-count (jcode-emacs--connection-pending conn)) 0))))

(ert-deftest jcode-emacs-test-hello-ok-wrong-version-rejected ()
  "hello_ok with an unsupported negotiated version fails the connection."
  (let* ((state (jcode-emacs-test--new-state))
         (conn (jcode-emacs-test--state-conn state)))
    (jcode-emacs-protocol-hello conn)
    (jcode-emacs-test--feed-line
     state
     "{\"v\":1,\"reply_to\":1,\"ev\":\"hello_ok\",\"version\":2,\"server\":\"jcode/future\",\"capabilities\":[]}")
    (should (eq (jcode-emacs--connection-status conn) 'error))
    (should (jcode-emacs--connection-fatal conn))
    (should (string-match-p "requires v1"
                           (jcode-emacs--connection-last-error conn)))))

(ert-deftest jcode-emacs-test-reply-to-callback ()
  "A reply_to frame invokes the matching request callback once."
  (let* ((state (jcode-emacs-test--new-state))
         (conn (jcode-emacs-test--state-conn state))
         (calls 0)
         (reply nil))
    (let ((id (jcode-emacs-protocol-request
               conn "ping" nil (lambda (frame) (setq calls (1+ calls) reply frame)) 5)))
      (should (= id 1))
      (jcode-emacs-test--feed-line state "{\"v\":1,\"reply_to\":1,\"ev\":\"pong\"}"))
    (should (= calls 1))
    (should (equal (gethash "ev" reply) "pong"))
    (should (= (hash-table-count (jcode-emacs--connection-pending conn)) 0))
    ;; A duplicate reply for the same id is ignored (no second callback).
    (jcode-emacs-test--feed-line state "{\"v\":1,\"reply_to\":1,\"ev\":\"pong\"}")
    (should (= calls 1))))

(ert-deftest jcode-emacs-test-unknown-event-skipped ()
  "Unknown event kinds are counted and skipped, not fatal."
  (let* ((state (jcode-emacs-test--new-state))
         (conn (jcode-emacs-test--state-conn state)))
    (jcode-emacs-test--feed-line state "{\"v\":1,\"ev\":\"mystery_event\",\"x\":1}")
    (jcode-emacs-test--feed-line state "{\"v\":1,\"ev\":\"unknown\"}")
    (should (= (jcode-emacs--connection-unknown-events conn) 2))
    (should (eq (jcode-emacs--connection-status conn) 'connecting))
    (should-not (jcode-emacs--connection-fatal conn))
    (should-not (jcode-emacs-test--events state))))

(ert-deftest jcode-emacs-test-v2-frame-rejected ()
  "A frame with v != 1 stops the connection with an actionable error."
  (let* ((state (jcode-emacs-test--new-state))
         (conn (jcode-emacs-test--state-conn state))
         (called nil))
    (jcode-emacs-protocol-request conn "ping" nil (lambda (_f) (setq called t)))
    (jcode-emacs-test--feed-line
     state "{\"v\":2,\"reply_to\":1,\"ev\":\"pong\"}")
    (should (eq (jcode-emacs--connection-status conn) 'error))
    (should (jcode-emacs--connection-fatal conn))
    (should (string-match-p "version" (jcode-emacs--connection-last-error conn)))
    (should-not called)
    (should-not (jcode-emacs-test--events state))
    ;; Further frames are ignored after the fatal version mismatch.
    (jcode-emacs-test--feed-line state "{\"v\":1,\"ev\":\"session_status\",\"status\":\"idle\"}")
    (should-not (jcode-emacs-test--events state))))

(ert-deftest jcode-emacs-test-malformed-frame-skipped ()
  "Malformed JSON is logged/skipped while later valid frames still work."
  (let* ((state (jcode-emacs-test--new-state))
         (conn (jcode-emacs-test--state-conn state)))
    (jcode-emacs-test--feed-line state "this is not json")
    (jcode-emacs-test--feed-line state "{\"v\":1,\"ev\":\"session_status\",\"session_id\":\"s\",\"status\":\"idle\"}")
    (should (= (jcode-emacs--connection-malformed-count conn) 1))
    (should (= (jcode-emacs--connection-consecutive-malformed conn) 0))
    (should (= (length (jcode-emacs-test--events state)) 1))
    (should (equal (car (car (jcode-emacs-test--events state))) "session_status"))))

(ert-deftest jcode-emacs-test-request-timeout ()
  "An unanswered request times out with a synthetic error frame."
  (let* ((state (jcode-emacs-test--new-state))
         (conn (jcode-emacs-test--state-conn state))
         (reply nil))
    (jcode-emacs-protocol-request
     conn "ping" nil (lambda (frame) (setq reply frame)) 0.05)
    (should (jcode-emacs-test--wait-until (lambda () reply) 2))
    (should (equal (gethash "ev" reply) "error"))
    (should (equal (gethash "code" reply) "timeout"))
    (should (equal (gethash "reply_to" reply) 1))
    (should (= (hash-table-count (jcode-emacs--connection-pending conn)) 0))))

(provide 'jcode-emacs-test-protocol)

;;; jcode-emacs-test-protocol.el ends here
