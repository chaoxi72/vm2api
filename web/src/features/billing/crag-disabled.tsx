import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'

/** CRAG is intentionally disabled for the internal CLIProxyApi deployment. */
export function CragDisabledPage() {
  return (
    <div className='mx-auto w-full max-w-3xl p-4 md:p-6'>
      <Card>
        <CardHeader>
          <CardTitle>内部部署未启用订阅资源</CardTitle>
        </CardHeader>
        <CardContent>
          <Alert>
            <AlertTitle>CRAG 功能已关闭</AlertTitle>
            <AlertDescription>
              当前内部部署只提供模型代理、账号管理、权限控制和请求调度，不使用 CRAG 订阅、签名载荷或宿主机资源商城。
            </AlertDescription>
          </Alert>
        </CardContent>
      </Card>
    </div>
  )
}
