;;; jcode-emacs-test-models.el --- model selector and routes ERT tests -*- lexical-binding: t; -*-

;;; Commentary:

;; Coverage for #13: refreshing model selector with provider/current/
;; availability annotations, set_model error feedback without losing the
;; draft, and the current model/routes view.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'jcode-emacs)
(require 'jcode-emacs-test-m1-helpers)
(require 'jcode-emacs-test-m3)

(defun jcode-emacs-test-models--route-runtime-info (ctx)
  "Route a realistic `runtime_info' event with routes into CTX."
  (jcode-emacs-test-m3--route
   ctx "runtime_info"
   (list
    "provider" "Ollama"
    "model" "deepseek-v4.1-flash:cloud"
    "routes"
    (vector
     (jcode-emacs-test-m3--ht
      "model" "deepseek-v4.1-flash:cloud" "provider" "Ollama"
      "api_method" "ollama" "available" t "detail" nil)
     (jcode-emacs-test-m3--ht
      "model" "claude-opus-5" "provider" "Anthropic"
      "api_method" "claude-api" "available" t "detail" nil)
     (jcode-emacs-test-m3--ht
      "model" "gpt-5" "provider" "OpenAI"
      "api_method" "openai" "available" :false "detail" "no API key")))))

(ert-deftest jcode-emacs-test-models-selector-refresh-and-annotation ()
  "Selector refreshes list_models, annotates candidates, and resolves ids."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-models-sel"))
         (session (jcode-emacs-test--ctx-session ctx))
         (calls nil)
         (selected "Anthropic/claude-opus-5")
         (call-count 0))
    (unwind-protect
        (progn
          ;; Stale cache must not skip list_models.
          (setf (jcode-emacs--session-models session) '("stale-model")
                (jcode-emacs--session-models-current session) "stale-model")
          (jcode-emacs-test-models--route-runtime-info ctx)
          (cl-letf (((symbol-function 'completing-read)
                     (lambda (prompt candidates &optional _pred _req _init _hist def annotation)
                       (setq call-count (1+ call-count)
                             calls (list :prompt prompt
                                         :candidates candidates
                                         :def def
                                         :annotation
                                         (or annotation
                                             (plist-get
                                              completion-extra-properties
                                              :annotation-function))))
                       (if (= call-count 1) selected ""))))
            (jcode-emacs-select-model session)
            (let ((req (jcode-emacs-test-m3--last-sent ctx "list_models")))
              (should req)
              (should (equal (gethash "session_id" req) "s-models-sel")))
            (jcode-emacs-test-m3--feed-reply
             ctx (gethash "id" (jcode-emacs-test-m3--last-sent ctx "list_models"))
             "models"
             (list (cons 'session_id "s-models-sel")
                   (cons 'models (vector "claude-opus-5" "gpt-5"))
                   (cons 'current "gpt-5")))
            (should (= call-count 1))
            (let ((candidates (plist-get calls :candidates))
                  (annotation (plist-get calls :annotation)))
              (should (member "Anthropic/claude-opus-5" candidates))
              (should (member "OpenAI/gpt-5" candidates))
              (should (equal (plist-get calls :def) "OpenAI/gpt-5"))
              (should (string-match-p
                       "available"
                       (funcall annotation "Anthropic/claude-opus-5")))
              (should (string-match-p
                       "\\[current\\]"
                       (funcall annotation "OpenAI/gpt-5")))
              (should (string-match-p
                       "unavailable: no API key"
                       (funcall annotation "OpenAI/gpt-5"))))
            (let ((setreq (jcode-emacs-test-m3--last-sent ctx "set_model")))
              (should setreq)
              (should (equal (gethash "model" setreq) "claude-opus-5"))
              (should (equal (gethash "session_id" setreq) "s-models-sel"))
              (jcode-emacs-test-m3--feed-reply
               ctx (gethash "id" setreq) "ok" nil))
            (jcode-emacs-test-m3--route
             ctx "model_info" (list "provider" "Anthropic"
                                    "model" "claude-opus-5"))
            (should (string-match-p
                     "Anthropic/claude-opus-5"
                     (jcode-emacs-session-header-line session)))
            ;; A second opening refreshes again despite the cached models.
            (let ((before (length (jcode-emacs-test-m3--sent ctx "list_models"))))
              (jcode-emacs-select-model session)
              (should (= (length (jcode-emacs-test-m3--sent ctx "list_models"))
                         (1+ before)))
              (jcode-emacs-test-m3--feed-reply
               ctx (gethash "id" (jcode-emacs-test-m3--last-sent ctx "list_models"))
               "models"
               (list (cons 'session_id "s-models-sel")
                     (cons 'models (vector "claude-opus-5" "gpt-5"))
                     (cons 'current "claude-opus-5")))))
      (jcode-emacs-test--cleanup ctx)))))

(ert-deftest jcode-emacs-test-models-errors-preserve-draft ()
  "list_models and set_model errors are readable and keep the draft."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-models-err"))
         (session (jcode-emacs-test--ctx-session ctx))
         (input (jcode-emacs--session-input-buffer session))
         (messages nil))
    (unwind-protect
        (progn
          (with-current-buffer input
            (erase-buffer)
            (insert "draft text"))
          (cl-letf (((symbol-function 'message)
                     (lambda (fmt &rest args)
                       (push (apply #'format fmt args) messages))))
            (jcode-emacs-select-model session)
            (let ((req (jcode-emacs-test-m3--last-sent ctx "list_models")))
              (should req)
              (jcode-emacs-test-m3--feed-reply
               ctx (gethash "id" req) "error"
               (list (cons 'message "boom"))))
            (should (cl-some (lambda (m)
                               (string-match-p "list_models error: boom" m))
                             messages))
            (should (string-match-p
                     "list_models error: boom"
                     (jcode-emacs-test-m3--buffer-text session)))
            (with-current-buffer input
              (should (string-match-p "draft text" (buffer-string))))
            (should-not (jcode-emacs-test-m3--last-sent ctx "set_model"))
            ;; set_model error branch.
            (jcode-emacs-commands-set-model session "broken")
            (let ((setreq (jcode-emacs-test-m3--last-sent ctx "set_model")))
              (should setreq)
              (jcode-emacs-test-m3--feed-reply
               ctx (gethash "id" setreq) "error"
               (list (cons 'message "nope"))))
            (should (cl-some (lambda (m)
                               (string-match-p "set_model error: nope" m))
                             messages))
            (should (string-match-p
                     "set_model error: nope"
                     (jcode-emacs-test-m3--buffer-text session)))
            (with-current-buffer input
              (should (string-match-p "draft text" (buffer-string))))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-models-show-routes-buffer ()
  "`jcode-emacs-show-model-routes' shows current model and route details."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-models-view"))
         (session (jcode-emacs-test--ctx-session ctx))
         (buf-name jcode-emacs-models-buffer-name))
    (unwind-protect
        (progn
          (jcode-emacs-test-models--route-runtime-info ctx)
          (let ((buf (jcode-emacs-show-model-routes session)))
            (should (eq buf (get-buffer buf-name)))
            (with-current-buffer buf
              (should (derived-mode-p 'jcode-emacs-models-mode))
              (let ((text (buffer-string)))
                (should (string-match-p
                         "Current: Ollama/deepseek-v4.1-flash:cloud" text))
                (should (string-match-p
                         "\\[available\\] \\[current\\] Ollama/deepseek-v4.1-flash:cloud"
                         text))
                (should (string-match-p
                         "\\[available\\] Anthropic/claude-opus-5"
                         text))
                (should (string-match-p
                         "\\[unavailable\\] OpenAI/gpt-5" text))
                (should (string-match-p "no API key" text))
                (should (eq (key-binding (kbd "g"))
                            'jcode-emacs-models-refresh))))
            (with-current-buffer (jcode-emacs--session-buffer session)
              (should (eq (key-binding (kbd "C-c j D"))
                          'jcode-emacs-show-model-routes)))))
      (when (get-buffer buf-name)
        (kill-buffer buf-name))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-models-routes-refresh-multi-session ()
  "First render binds the session; g refresh works with two sessions."
  (let* ((ctx-a (jcode-emacs-test--new-session-ctx "s-models-a"))
         (ctx-b (jcode-emacs-test--new-session-ctx "s-models-b"))
         (session-a (jcode-emacs-test--ctx-session ctx-a))
         (session-b (jcode-emacs-test--ctx-session ctx-b))
         (buf-name jcode-emacs-models-buffer-name))
    (unwind-protect
        (progn
          (setf (jcode-emacs--session-provider session-a) "Anthropic"
                (jcode-emacs--session-model session-a) "claude-opus-5"
                (jcode-emacs--session-provider session-b) "OpenAI"
                (jcode-emacs--session-model session-b) "gpt-5")
          (let ((buf (jcode-emacs-show-model-routes session-a)))
            (should (eq (buffer-local-value 'jcode-emacs-models--session buf)
                        session-a))
            (with-current-buffer buf
              (should (string-match-p "Anthropic/claude-opus-5"
                                      (buffer-string)))
              (should-not (string-match-p "OpenAI/gpt-5"
                                           (buffer-string)))
              ;; g refresh must keep the binding and render session-a.
              (jcode-emacs-models-refresh)
              (should (eq jcode-emacs-models--session session-a))
              (should (string-match-p "Anthropic/claude-opus-5"
                                      (buffer-string)))
              (should-not (string-match-p "OpenAI/gpt-5"
                                           (buffer-string))))))
      (when (get-buffer buf-name)
        (kill-buffer buf-name))
      (jcode-emacs-test--cleanup ctx-a)
      (jcode-emacs-test--cleanup ctx-b))))

(ert-deftest jcode-emacs-test-models-routes-window-selects-and-refreshes ()
  "C-c j D selects the models window and g refreshes it in place."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-models-win"))
         (session (jcode-emacs-test--ctx-session ctx))
         (chat (jcode-emacs--session-buffer session))
         (buf-name jcode-emacs-models-buffer-name)
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil))
          (setf (jcode-emacs--session-provider session) "Anthropic"
                (jcode-emacs--session-model session) "claude-opus-5")
          (delete-other-windows)
          (jcode-emacs-sessions-show session)
          (select-window (get-buffer-window chat))
          (set-buffer chat)
          (call-interactively #'jcode-emacs-show-model-routes)
          (let ((buf (get-buffer buf-name)))
            (should buf)
            (should (eq (window-buffer (selected-window)) buf))
            (let ((windows-before (length (window-list))))
              (with-current-buffer buf
                (jcode-emacs-models-refresh))
              (should (= (length (window-list)) windows-before))
              (should (eq (window-buffer (selected-window)) buf))
              (should (eq (buffer-local-value 'jcode-emacs-models--session buf)
                          session)))))
      (set-window-configuration config)
      (when (get-buffer buf-name)
        (kill-buffer buf-name))
      (jcode-emacs-test--cleanup ctx))))

(provide 'jcode-emacs-test-models)
;;; jcode-emacs-test-models.el ends here
