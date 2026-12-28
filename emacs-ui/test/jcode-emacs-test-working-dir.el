;;; jcode-emacs-test-working-dir.el --- working_dir normalization ERT tests -*- lexical-binding: t; -*-

;;; Commentary:

;; Regression coverage for #9: create_session must send an absolute
;; `working_dir' even when `default-directory' (or `read-directory-name')
;; abbreviates a path under $HOME as "~/...".

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'json)
(require 'jcode-emacs)
(require 'jcode-emacs-test-helpers)
(require 'jcode-emacs-test-m1-helpers)

(defun jcode-emacs-test-working-dir--last-create (ctx)
  "Return the most recent `create_session' request frame in CTX."
  (car (last (cl-remove-if-not
              (lambda (frame)
                (equal (gethash "req" frame) "create_session"))
              (jcode-emacs-test--sent-frames-ctx ctx)))))

(ert-deftest jcode-emacs-test-working-dir-expands-tilde-for-new-session ()
  "new-session expands an abbreviated ~/ default-directory for create_session."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-wd-tilde"))
         (conn (jcode-emacs-test--ctx-conn ctx))
         (default-directory "~/")
         (expected (expand-file-name "~/")))
    (unwind-protect
        (progn
          (jcode-emacs-new-session conn)
          (let* ((req (jcode-emacs-test-working-dir--last-create ctx))
                 (wd (and req (gethash "working_dir" req))))
            (should req)
            (should (stringp wd))
            (should (file-name-absolute-p wd))
            (should-not (string-prefix-p "~" wd))
            (should (equal wd expected))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-working-dir-absolute-path-unchanged ()
  "An already absolute working_dir is sent unchanged."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-wd-abs"))
         (conn (jcode-emacs-test--ctx-conn ctx))
         (dir (expand-file-name "/tmp/jcode-work-dir/"))
         (default-directory dir))
    (unwind-protect
        (progn
          (jcode-emacs-sessions-create conn dir)
          (let* ((req (jcode-emacs-test-working-dir--last-create ctx))
                 (wd (and req (gethash "working_dir" req))))
            (should req)
            (should (equal wd dir))
            (should (file-name-absolute-p wd))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-working-dir-expands-read-directory-name ()
  "Interactive `read-directory-name' result (unexpanded ~/) is expanded."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-wd-prefix"))
         (conn (jcode-emacs-test--ctx-conn ctx))
         (default-directory "/tmp/"))
    (unwind-protect
        (progn
          (cl-letf (((symbol-function 'called-interactively-p)
                     (lambda (&optional _kind) t))
                    ((symbol-function 'read-directory-name)
                     (lambda (&rest _) "~/abbrev-dir/")))
            (let ((current-prefix-arg '(4)))
              (jcode-emacs-new-session conn)))
          (let* ((req (jcode-emacs-test-working-dir--last-create ctx))
                 (wd (and req (gethash "working_dir" req))))
            (should req)
            (should (equal wd (expand-file-name "~/abbrev-dir/")))
            (should (file-name-absolute-p wd))
            (should-not (string-prefix-p "~" wd))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-working-dir-omitted-when-empty ()
  "Create without working_dir does not send a working_dir field."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-wd-none"))
         (conn (jcode-emacs-test--ctx-conn ctx)))
    (unwind-protect
        (progn
          (jcode-emacs-sessions-create conn)
          (let ((req (jcode-emacs-test-working-dir--last-create ctx)))
            (should req)
            (should-not (gethash "working_dir" req))))
      (jcode-emacs-test--cleanup ctx))))

(provide 'jcode-emacs-test-working-dir)

;;; jcode-emacs-test-working-dir.el ends here
