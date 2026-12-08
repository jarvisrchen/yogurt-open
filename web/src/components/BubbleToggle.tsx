import { MessageCircle, MessageCircleOff } from "lucide-react";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { activeRecordingKey, setBubbleHidden } from "../lib/api/meetings";

interface Props {
  meetingId: string;
  hidden: boolean;
  onError: (message: string) => void;
}

export function BubbleToggle({ meetingId, hidden, onError }: Props) {
  const qc = useQueryClient();
  const set = useMutation({
    mutationFn: (next: boolean) => setBubbleHidden(meetingId, next),
    onSuccess: () => qc.invalidateQueries({ queryKey: activeRecordingKey }),
    onError: (e) => onError(e instanceof Error ? e.message : "Couldn't change the bubble"),
  });
  const label = "Hide the meeting bubble for this meeting";
  return (
    <button
      type="button"
      aria-label={label}
      aria-pressed={hidden}
      title={hidden ? "Show the meeting bubble again" : label}
      disabled={set.isPending}
      onClick={() => set.mutate(!hidden)}
      className={`shrink-0 p-1.5 rounded-button ${hidden ? "text-ink" : "text-mut"} hover:text-ink hover:bg-line/40 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue/40`}
    >
      {hidden ? <MessageCircleOff size={16} aria-hidden /> : <MessageCircle size={16} aria-hidden />}
    </button>
  );
}
