import type { ReactElement } from "react";
import type { DashboardState, GetActivityResponse } from "@/src/proto/taktdash";
import { ActivityContent } from "@/src/components/activity-content";
import { ActivityLoader, type ActivitySearchParams } from "@/src/components/activity-loader";
import { activityFilterFromQuery } from "@/src/state/activity";

export type ActivityPageProps = {
  state?: DashboardState;
  response?: GetActivityResponse;
  now?: Date;
  searchParams?: ActivitySearchParams;
};

async function ActivityContentFromSearchParams({
  state,
  response,
  now,
  searchParams,
}: {
  state: DashboardState;
  response: GetActivityResponse;
  now: Date;
  searchParams: ActivitySearchParams;
}): Promise<ReactElement> {
  const filter = activityFilterFromQuery(await searchParams);
  return <ActivityContent state={state} response={response} now={now} filter={filter} />;
}

export default function ActivityPage({ state, response, now, searchParams }: ActivityPageProps): ReactElement {
  if (state !== undefined && response !== undefined) {
    if (searchParams === undefined) {
      return <ActivityContent state={state} response={response} now={now ?? new Date()} />;
    }
    return (
      <ActivityContentFromSearchParams
        state={state}
        response={response}
        now={now ?? new Date()}
        searchParams={searchParams}
      />
    );
  }
  return <ActivityLoader searchParams={searchParams} />;
}
