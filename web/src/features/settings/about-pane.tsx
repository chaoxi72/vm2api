import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'

/** Local-only product information. Remote release checks and links are disabled. */
export function AboutPane() {
  return (
    <div className='space-y-3'>
      <Card>
        <CardHeader>
          <CardTitle>关于 CLIProxyApi</CardTitle>
        </CardHeader>
        <CardContent className='space-y-3 text-sm'>
          <dl className='grid gap-2 sm:grid-cols-2'>
            <div>
              <dt className='text-muted-foreground'>产品</dt>
              <dd className='font-medium'>CLIProxyApi</dd>
            </div>
            <div>
              <dt className='text-muted-foreground'>运行方式</dt>
              <dd className='font-medium'>本地控制面</dd>
            </div>
          </dl>
          <Alert>
            <AlertTitle>远程版本检查已关闭</AlertTitle>
            <AlertDescription>
              当前控制面不会连接外部代码仓库、文档站点或远程发布服务。版本升级请在部署主机上使用本地源码和 Docker Compose 完成。
            </AlertDescription>
          </Alert>
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle>本地更新</CardTitle>
        </CardHeader>
        <CardContent className='space-y-3 text-sm'>
          <p className='text-muted-foreground'>
            在部署目录执行本地构建和重启。现有 PostgreSQL、Redis、槽位数据和凭证卷会继续保留。
          </p>
          <pre className='overflow-x-auto rounded-md bg-muted px-3 py-2 font-mono text-xs'>
            docker compose up -d --build
          </pre>
        </CardContent>
      </Card>
    </div>
  )
}
