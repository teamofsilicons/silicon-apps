/**
 * At the top of the page when the visitor has a session that could not be confirmed (getVisitor, lib/session.ts): the
 * page still opens, without what needs an account. Server-rendered.
 */
import { Alert } from "@teamofsilicons/silicon-ui/alert";
import styles from "./report.module.css";

export function SessionNotice() {
  return (
    <div className={styles.notice}>
      <Alert tone="warning" title="We couldn’t check your sign-in">You can browse as usual. Reload the page in a moment to use your account; if that doesn’t help, sign in again.</Alert>
    </div>
  );
}
