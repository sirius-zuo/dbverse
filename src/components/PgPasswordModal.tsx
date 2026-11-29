import { useState, type FormEvent } from "react";
import { extractApiError } from "../api/errors";

interface Props {
  profileName: string;
  useSsh?: boolean;
  onConfirm(password: string, sshPassword?: string): void | Promise<void>;
  onCancel(): void;
}

export function PgPasswordModal({ profileName, useSsh, onConfirm, onCancel }: Props) {
  const [password, setPassword] = useState("");
  const [sshPassword, setSshPassword] = useState("");
  const [working, setWorking] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function connect(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    setWorking(true);
    setError(null);
    try {
      await onConfirm(password, useSsh ? sshPassword : undefined);
    } catch (error) {
      setError(extractApiError(error, "Could not open the connection."));
    } finally {
      setWorking(false);
    }
  }

  return (
    <div className="modal-overlay">
      <form className="modal" role="dialog" aria-modal="true" aria-label="Connection password" onSubmit={connect}>
        <h3>Connect to {profileName}</h3>
        <label className="field-label">
          Password
          <input type="password" autoFocus aria-label="Password"
            value={password} onChange={(event) => setPassword(event.target.value)}
            placeholder="Leave blank if no password" />
        </label>
        {useSsh && <label className="field-label">
          SSH password
          <input type="password" required value={sshPassword}
            onChange={(event) => setSshPassword(event.target.value)} />
        </label>}
        {error && <div className="error-banner" role="alert">{error}</div>}
        <div className="modal-actions">
          <button type="submit" disabled={working}>Connect</button>
          <button type="button" disabled={working} onClick={onCancel}>Cancel</button>
        </div>
      </form>
    </div>
  );
}
