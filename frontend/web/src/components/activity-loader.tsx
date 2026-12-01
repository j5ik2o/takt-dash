import type { ReactElement } from "react";
import { BackendUnavailableError, backendUnavailableSituation, getBackendClient } from "../grpc/client";
import type { GetActivityResponse } from "../proto/taktdash";
import { activityFilterFromQuery, type ActivityFilter } from "../state/activity";
import { createLastLoaded } from "../state/last-loaded";
import { loadServerState } from "../state/server-state";
import { measurePage } from "../telemetry/timing";
import { BackendUnavailableOver } from "./backend-unavailable-notice";
import { ActivityContent } from "./activity-content";

const lastActivity = createLastLoaded<{ response: GetActivityResponse; readAt: Date }>(1);
const ACTIVITY_KEY = "activity";

export type ActivitySearchParams = Promise<Record<string, string | string[] | undefined>>;

export async function ActivityLoader(
  props: { searchParams?: ActivitySearchParams } = {},
): Promise<ReactElement> {
  const filter: ActivityFilter | undefined =
    props.searchParams === undefined ? undefined : activityFilterFromQuery(await props.searchParams);
  return measurePage("/activity", async (timing) => {
    const shared = await loadServerState();
    const render = (
      error: BackendUnavailableError | undefined,
      loaded: { response: GetActivityResponse; readAt: Date } | undefined,
    ): ReactElement => (
      <BackendUnavailableOver situation={error === undefined ? undefined : backendUnavailableSituation(error)}>
        {loaded !== undefined && (error === undefined || shared.snapshotLoaded) ? (
          <ActivityContent state={shared.state} response={loaded.response} now={loaded.readAt} filter={filter} />
        ) : null}
      </BackendUnavailableOver>
    );
    let response: GetActivityResponse;
    try {
      response = await getBackendClient().getActivity(timing);
    } catch (error) {
      if (!(error instanceof BackendUnavailableError)) {
        throw error;
      }
      return render(shared.error ?? error, lastActivity.recall(ACTIVITY_KEY));
    }
    const loaded = { response, readAt: new Date() };
    lastActivity.remember(ACTIVITY_KEY, loaded);
    return render(shared.error, loaded);
  });
}
